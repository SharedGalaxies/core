//! The web app as it is served: what each page and asset is, what a browser may do with it, and
//! that nobody's words can become markup in it.

mod support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sg_modules::{
    AssetPackRequirement, GalaxySupport, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1,
};
use sg_platform::fixtures::GALAXIES;
use sg_platform::oauth::LinkFailure;
use sg_platform::routes::SignInFailure;
use sg_platform::store::{Choice, SqliteStore};
use sg_platform_api::{HostedSpace, NodeHeartbeat, PublicPassport, Rule};
use sg_proto::SuiOpen;
use support::{cookies, run_page, Answer, Galaxies, TempDir, TestPlatform, AUDIENCE, START, VOS};

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
    img-src 'self' data:; connect-src 'self'; form-action 'self'; base-uri 'none'; \
    frame-ancestors 'none'";

/// A page of every kind, with the menu entry that is marked and the script that fills it.
const PAGES: [(&str, &str, &str); 9] = [
    ("/spaces", "spaces", "spaces.js"),
    ("/my-spaces", "spaces", "my-spaces.js"),
    ("/create-space", "spaces", "create-space.js"),
    ("/enter?space=cantina", "spaces", "enter.js"),
    ("/holonet", "holonet", "holonet.js"),
    ("/communities", "communities", "communities.js"),
    ("/communities/the-long-table", "communities", "community.js"),
    ("/passport", "passport", "passport.js"),
    ("/passport/mirren", "passport", "passport.js"),
];

/// What a player could type to become part of a page.
const HOSTILE: [&str; 4] = [
    "<script>steal()</script>",
    "\"><img src=x onerror=steal()>",
    "' onfocus='steal()' x='",
    "javascript:steal()",
];

fn web() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("web")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(web().join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// Every file under `web/`, by its path from there.
fn files() -> Vec<String> {
    let mut found = Vec::new();
    let mut directories = vec![web()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                directories.push(path);
            } else {
                let name = path.strip_prefix(web()).unwrap().to_str().unwrap();
                found.push(name.to_owned());
            }
        }
    }
    found.sort();
    found
}

fn with_extension(extension: &str) -> Vec<String> {
    let mut files = files();
    files.retain(|name| name.ends_with(extension));
    assert!(!files.is_empty(), "{extension}");
    files
}

/// The text between each `open` and the next `close`.
fn between<'a>(text: &'a str, open: &'a str, close: &'a str) -> impl Iterator<Item = &'a str> {
    text.split(open)
        .skip(1)
        .map(move |rest| rest.split(close).next().unwrap())
}

#[track_caller]
fn is_guarded(answer: &Answer, what: &str) {
    assert_eq!(answer.headers["content-security-policy"], POLICY, "{what}");
    assert_eq!(answer.headers["x-content-type-options"], "nosniff");
    assert_eq!(answer.headers["referrer-policy"], "same-origin");
    assert_eq!(
        answer
            .headers
            .get_all("content-security-policy")
            .iter()
            .count(),
        1
    );
}

#[tokio::test]
async fn every_page_is_whole_and_guarded() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    for (path, section, script) in PAGES {
        let page = browser.get(path).await.ok();
        is_guarded(&page, path);
        assert_eq!(page.headers["content-type"], "text/html; charset=utf-8");
        assert_eq!(page.headers["cache-control"], "no-cache");
        assert!(!page.headers.contains_key("set-cookie"));
        let html = &page.body;
        assert!(html.starts_with("<!doctype html>\n<html lang=\"en\">"));
        assert!(!html.contains("{{"), "{path} has an unfilled placeholder");
        assert!(html.contains("width=device-width, initial-scale=1"));
        let menu: Vec<&str> = between(html, "data-section=\"", ">").collect();
        assert_eq!(menu.len(), 4);
        let marked = format!("{section}\" aria-current=\"page\"");
        assert_eq!(menu.iter().filter(|entry| **entry == marked).count(), 1);
        assert_eq!(html.matches("aria-current").count(), 1);
        let source = format!("<script type=\"module\" src=\"/assets/{script}\"></script>");
        assert!(html.contains(&source), "{path}");
        for landmark in ["<main id=\"main\"", "href=\"#main\"", "<nav ", "<noscript>"] {
            assert_eq!(html.matches(landmark).count(), 1, "{path} {landmark}");
        }
    }
    let home = browser.get("/").await;
    assert_eq!(home.status, StatusCode::SEE_OTHER);
    assert_eq!(home.headers["location"], "/spaces");
    is_guarded(&home, "/");
    for missing in [
        "/nothing",
        "/assets/nothing.js",
        "/assets/../web.rs",
        "/passport/a/b",
    ] {
        let answer = browser.get(missing).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{missing}");
        is_guarded(&answer, missing);
    }
}

#[tokio::test]
async fn every_file_is_served_as_what_it_is() {
    let platform = TestPlatform::start().await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut served: BTreeSet<String> = platform
        .routes()
        .iter()
        .filter_map(|route| route.path.strip_prefix("/assets/"))
        .map(str::to_owned)
        .collect();
    for name in files() {
        // Pages are put together from these.
        if name.ends_with(".html") {
            continue;
        }
        assert!(served.remove(&name), "{name} is not served");
        let address = format!("{}/assets/{name}", platform.public_url);
        let response = http.get(address).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let headers = response.headers().clone();
        let body = response.bytes().await.unwrap();
        assert_eq!(body, std::fs::read(web().join(&name)).unwrap(), "{name}");
        let (kind, cache) = match name.rsplit('.').next().unwrap() {
            "css" => ("text/css; charset=utf-8", "no-cache"),
            "js" => ("text/javascript; charset=utf-8", "no-cache"),
            "svg" => ("image/svg+xml", "no-cache"),
            "txt" => ("text/plain; charset=utf-8", "public, max-age=604800"),
            "woff2" => ("font/woff2", "public, max-age=604800"),
            other => panic!("{other} files have no content type here"),
        };
        assert_eq!(headers["content-type"], kind, "{name}");
        assert_eq!(headers["cache-control"], cache, "{name}");
        let answer = Answer {
            status: StatusCode::OK,
            headers,
            body: String::new(),
        };
        is_guarded(&answer, &name);
    }
    assert!(served.is_empty(), "served but not in web/: {served:?}");
}

#[test]
fn nothing_can_turn_text_into_markup_or_code() {
    let sinks = [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "Function(",
        "createContextualFragment",
        "DOMParser",
        "setHTML",
        "parseHTML",
        "srcdoc",
        "import(",
        "javascript:",
    ];
    for name in files() {
        if name.ends_with(".woff2") {
            continue;
        }
        let text = read(&name);
        for sink in sinks {
            assert!(!text.contains(sink), "{name} has {sink}");
        }
    }
    // A timer given text would run it.
    for name in with_extension(".js") {
        let text = read(&name);
        for timer in ["setTimeout(", "setInterval("] {
            for argument in between(&text, timer, ",") {
                assert!(!argument.starts_with(['\'', '"', '`']), "{name} {argument}");
            }
        }
        // One place sets attributes from outside, and it knows which ones are safe.
        if name != "dom.js" {
            for attribute in between(&text, "setAttribute(", ",") {
                assert!(attribute.starts_with("'aria-"), "{name} {attribute}");
            }
        }
    }
}

#[test]
fn pages_have_no_inline_script_or_style() {
    for name in with_extension(".html") {
        let html = read(&name);
        assert!(!html.contains("<style"), "{name}");
        for tag in between(&html, "<", ">") {
            for (at, _) in tag.match_indices(' ') {
                let attribute = tag[at + 1..].trim_start();
                assert!(!attribute.starts_with("on"), "{name} <{tag}>");
                assert!(!attribute.starts_with("style"), "{name} <{tag}>");
            }
        }
        for script in between(&html, "<script", "</script>") {
            assert!(script.contains("src=\"/assets/"), "{name}");
            assert!(script.ends_with('>'), "{name} has an inline script");
        }
    }
}

#[test]
fn nothing_is_loaded_from_another_host() {
    const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
    // Shown inside an empty field, as examples of what to type.
    const EXAMPLES: [&str; 2] = ["'https://…'", "'https://discord.gg/…'"];
    let assets: BTreeSet<String> = files()
        .iter()
        .map(|name| format!("/assets/{name}"))
        .collect();
    for name in files() {
        if name.ends_with(".woff2") || name.ends_with(".txt") {
            continue;
        }
        let mut text = read(&name).replace(SVG_NAMESPACE, "");
        for example in EXAMPLES {
            text = text.replace(example, "");
        }
        assert!(!text.contains("://"), "{name} names another host");
        for start in ["\"//", "'//", "(//", "`//"] {
            assert!(!text.contains(start), "{name} names another host");
        }
        // What the files name is there.
        for (open, close) in [("url('", "'"), ("src=\"", "\""), ("from '", "'")] {
            for address in between(&text, open, close) {
                let address = address.replace("./", "/assets/");
                let known = assets.contains(&address) || address == "/assets/{{script}}";
                assert!(known, "{name}: {address}");
            }
        }
    }
}

/// Relative luminance as WCAG 2 defines it.
fn luminance(color: &str) -> f64 {
    let hex = color.strip_prefix('#').unwrap();
    let hex = match hex.len() {
        3 => hex.chars().flat_map(|digit| [digit, digit]).collect(),
        _ => hex.to_owned(),
    };
    let part = |at: usize| {
        let value = f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap()) / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * part(0) + 0.7152 * part(2) + 0.0722 * part(4)
}

fn contrast(one: &str, other: &str) -> f64 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

#[test]
fn text_can_be_read_on_every_ground() {
    let css = read("app.css");
    let token = |name: &str| {
        let open = format!("  --{name}: ");
        let value = between(&css, &open, ";").next();
        value.unwrap().to_owned()
    };
    assert_eq!(token("ground"), "#0c0906");
    assert_eq!(token("gold"), "#f5b335");
    // The lightest place that text stands on is the edge of the datapad's frame.
    let grounds = [
        "#000".to_owned(),
        token("black"),
        token("ground"),
        token("panel"),
        "#332a1d".to_owned(),
    ];
    let on_dark = ["bone", "sand", "dust", "gold", "gold-hi"];
    for ground in &grounds {
        for name in on_dark {
            let ratio = contrast(&token(name), ground);
            assert!(ratio >= 4.5, "{name} on {ground} is {ratio:.2}");
        }
        assert!(contrast(&token("control"), ground) >= 3.0);
    }
    for name in ["gold", "gold-hi"] {
        assert!(contrast(&token("ink"), &token(name)) >= 4.5);
    }
    for (id, _, color) in GALAXIES {
        assert!(contrast(color, &token("ground")) >= 4.5, "{id}");
    }
    // Text has no colour but these, the ink on gold and a galaxy's own.
    for rule in css.split(['{', '}', ';', '\n']).map(str::trim) {
        let Some(color) = rule.strip_prefix("color: ") else {
            continue;
        };
        let known = on_dark.iter().any(|name| color == format!("var(--{name})"))
            || ["var(--ink)", "var(--g, var(--gold))", "inherit"].contains(&color);
        assert!(known, "text in {color}");
    }
}

#[test]
fn focus_shows_and_motion_can_be_turned_off() {
    let css = read("app.css");
    assert!(css.contains(":focus-visible { outline: 2px solid var(--bone)"));
    for rule in css.split('}').filter(|rule| rule.contains("outline: none")) {
        let selector = rule.split('{').next().unwrap();
        assert!(selector.contains("main:focus, h1:focus"), "{selector}");
    }
    let still = between(&css, "@media (prefers-reduced-motion: reduce) {", "\n}");
    let still: String = still.collect();
    for property in ["animation", "transition"] {
        assert!(still.contains(property), "{property}");
    }
}

#[test]
fn each_state_of_a_room_has_its_line_and_its_action() {
    let script = read("spaces.js") + &read("shell.js");
    for words in [
        "Open now",
        "'here', 'here')}, from ",
        "Guild members only.",
        "Your galaxy doesn’t support what this room needs yet: ${names(entry.galaxy)}.",
        "Your game also needs the right version of ${names(entry.client)}.",
        "You can enter if your game has the right version of ${names(entry)}. If it does not, install it as a mod.",
        "Your galaxy doesn’t let its players into this room.",
        "Not available",
        "Enter from your game",
        "Tell me next time",
        "go to a Shared Spaces terminal and use it",
    ] {
        assert!(script.contains(words), "{words}");
    }
    assert!(script.contains("const EVERY_MS = 15_000;"));
    assert!(read("passport-owner.js").contains("Hidden. Only you see it."));
}

#[test]
fn every_way_a_link_can_fail_is_explained() {
    let script = read("passport.js");
    for failure in [
        LinkFailure::NotSignedIn,
        LinkFailure::Expired,
        LinkFailure::OtherSession,
        LinkFailure::Denied,
        LinkFailure::GalaxyRefused,
        LinkFailure::GalaxyClosed,
        LinkFailure::GalaxyUnavailable,
        LinkFailure::InvalidAnswer,
        LinkFailure::TooManyCharacters,
        LinkFailure::Superseded,
        LinkFailure::Internal,
    ] {
        let code = failure.code();
        assert!(script.contains(&format!("  {code}: ['")), "{code}");
    }
}

#[test]
fn every_way_a_sign_in_can_fail_is_explained() {
    let script = read("passport-sign-in.js");
    for failure in SignInFailure::ALL {
        let code = failure.code();
        assert!(script.contains(&format!("  {code}: ['")), "{code}");
    }
}

#[tokio::test]
async fn only_the_demo_says_that_its_content_is_invented() {
    const TAG: &str = "Demo data";
    let platform = TestPlatform::start().await;
    let demo = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| config.audience = "demo.localhost".into(),
        |_| {},
    )
    .await;
    for (path, _, _) in PAGES {
        let real = platform.browser().get(path).await.ok().body;
        let invented = demo.browser().get(path).await.ok().body;
        assert!(!real.contains(TAG), "{path}");
        assert_eq!(invented.matches(TAG).count(), 1, "{path}");
        let tag = "<span class=\"state state--concept\">Demo data</span>";
        assert_eq!(invented.replace(tag, ""), real, "{path}");
        // Names from the demo are in its database, not in the app.
        for (_, name, _) in GALAXIES {
            assert!(!real.contains(name), "{path} {name}");
        }
        assert!(!real.contains("Mirren") && !real.contains("Long Table"));
    }
}

#[tokio::test]
async fn a_page_is_the_same_for_everyone_and_repeats_nothing_from_its_address() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren.link("lowlight", "station-mirren", &[VOS]).await;
    let own = mirren.get("/passport").await.ok().body;
    assert_eq!(own, platform.browser().get("/passport").await.ok().body);
    let somebody = platform.browser().get("/passport/mirren").await.ok().body;
    assert_eq!(mirren.get("/passport/mirren").await.ok().body, somebody);
    assert_eq!(somebody, own);
    for address in [
        "nobody",
        "%3Cscript%3Esteal()%3C%2Fscript%3E",
        "%22%3E%3Cimg%20src=x%20onerror=steal()%3E",
        "x?link=%3Cscript%3E&x=javascript:steal()",
    ] {
        let page = mirren.get(&format!("/passport/{address}")).await.ok();
        assert_eq!(page.body, somebody, "{address}");
        let page = mirren.get(&format!("/communities/{address}")).await.ok();
        assert!(!page.body.contains("steal"), "{address}");
    }
}

#[tokio::test]
async fn hostile_words_stay_words() {
    let platform = TestPlatform::start().await;
    let mut mallory = platform.browser();
    mallory.sign_up("mallory").await;
    let mut pages = Vec::new();
    for (at, text) in HOSTILE.into_iter().enumerate() {
        let edit = json!({
            "published": true, "display_name": text, "role": text, "tagline": text,
            "plays_as": [text], "around": text,
        });
        mallory.patch("/api/v1/me/passport", edit).await.ok();
        let entry = json!({ "title": text, "when": "2025" });
        mallory.post("/api/v1/me/history", entry).await.ok();
        let passport = platform.browser().get("/api/v1/passports/mallory").await;
        is_guarded(&passport, "a Passport");
        assert_eq!(passport.headers["content-type"], "application/json");
        let passport: PublicPassport = passport.ok().json();
        assert_eq!(passport.display_name, text);
        assert_eq!(passport.tagline, text);
        assert_eq!(passport.plays_as, [text]);
        assert_eq!(passport.history.len(), at + 1);

        let slug = format!("hostile-{at}");
        let listing = json!({
            "slug": slug, "name": text, "blurb": text, "kind": "looking_for", "tags": [],
        });
        mallory.post("/api/v1/communities", listing).await.ok();
        let story = json!({ "section": "galaxy_news", "headline": text, "summary": text });
        let sent = mallory
            .send_with(
                Method::PUT,
                &format!("/api/v1/origin/stories/{slug}"),
                platform.adapter_headers("emberwake"),
                Some(story),
            )
            .await;
        assert_eq!(sent.status, StatusCode::CREATED, "{}", sent.body);
        pages.push(format!("/communities/{slug}"));
    }
    for (address, shown) in [
        ("/api/v1/communities", "name"),
        ("/api/v1/holonet", "headline"),
    ] {
        let answer = platform.browser().get(address).await.ok();
        is_guarded(&answer, address);
        assert_eq!(answer.headers["content-type"], "application/json");
        for text in HOSTILE {
            let text = Value::from(text).to_string();
            assert!(
                answer.body.contains(&format!("\"{shown}\":{text}")),
                "{address} {text}"
            );
        }
    }
    // The words are in the API's JSON and in no page.
    pages.extend(PAGES.map(|(path, _, _)| path.to_owned()));
    pages.push("/passport/mallory".into());
    for path in pages {
        for mut browser in [platform.browser(), mallory.clone()] {
            let page = browser.get(&path).await.ok();
            assert!(!page.body.contains("steal"), "{path}");
        }
    }
}

#[tokio::test]
async fn a_link_that_is_not_https_is_refused_before_it_is_kept() {
    let platform = TestPlatform::start().await;
    let mut mallory = platform.browser();
    mallory.sign_up("mallory").await;
    for (at, link) in [
        "javascript:steal()",
        "JaVaScRiPt://discord.gg/%0asteal()",
        "data:text/html,<script>steal()</script>",
        "http://discord.gg/x",
        "//discord.gg/x",
        "https://user:pass@discord.gg/x",
        "https://discord.gg/x",
    ]
    .into_iter()
    .enumerate()
    {
        // The last one shows that the link is all that is wrong with the others.
        let expected = match link {
            "https://discord.gg/x" => StatusCode::CREATED,
            _ => StatusCode::BAD_REQUEST,
        };
        let listing = json!({
            "slug": format!("link-{at}"), "name": "x", "kind": "discord", "tags": [],
            "invite_url": link,
        });
        let answer = mallory.post("/api/v1/communities", listing).await;
        assert_eq!(answer.status, expected, "{link}: {}", answer.body);
        let story = json!({ "section": "galaxy_news", "headline": "x", "link": link });
        let answer = mallory
            .send_with(
                Method::PUT,
                &format!("/api/v1/origin/stories/link-{at}"),
                platform.adapter_headers("emberwake"),
                Some(story),
            )
            .await;
        assert_eq!(answer.status, expected, "{link}: {}", answer.body);
    }
    // The page checks again, whatever the API said.
    let dom = read("dom.js");
    assert!(dom.contains("url.protocol === 'https:' && !url.username && !url.password"));
    assert!(dom.contains("rel: 'noopener noreferrer'"));
    for name in with_extension(".js") {
        assert!(
            name == "dom.js" || !read(&name).contains("_blank"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn the_preview_is_the_window_of_the_game() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    for (page, surface) in [
        ("spaces.js", "spaces"),
        ("holonet.js", "holonet"),
        ("communities.js", "communities"),
    ] {
        let address = format!("/api/v1/terminal/{surface}");
        let window: SuiOpen = browser.get(&address).await.ok().json();
        assert!(
            !window.title.is_empty() && !window.items.is_empty(),
            "{surface}"
        );
        assert!(read(page).contains(&format!("'{surface}'")), "{page}");
    }
    assert!(read("window.js").contains("`/api/v1/terminal/${surface}`"));
}

/// The names that a module exports.
fn exports(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for declared in between(text, "export ", "\n") {
        if let Some(list) = declared.strip_prefix("{ ") {
            let list = list.split(" }").next().unwrap().split(", ");
            names.extend(list.map(|name| name.rsplit(" as ").next().unwrap()));
        } else {
            let declared = declared.trim_start_matches("async ");
            let (_, name) = declared.split_once(' ').unwrap();
            let end = name.find(|c: char| !c.is_alphanumeric()).unwrap();
            names.push(&name[..end]);
        }
    }
    names
}

/// A name of another module that is called without an import breaks a page only once somebody gets
/// to that line.
#[test]
fn every_script_imports_what_it_calls_from_the_others() {
    let scripts = with_extension(".js");
    let texts: Vec<String> = scripts.iter().map(|name| read(name)).collect();
    let mut shared: BTreeSet<&str> = texts.iter().flat_map(|text| exports(text)).collect();
    // Also a variable of its own wherever it is not imported.
    shared.remove("values");
    for name in ["get", "getPage", "remove", "h", "load", "galaxyName"] {
        assert!(shared.contains(name), "{name}");
    }
    for (script, text) in scripts.iter().zip(&texts) {
        let imported: BTreeSet<&str> = between(text, "import { ", " } from")
            .flat_map(|names| names.split(", "))
            .collect();
        for (at, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") || code.starts_with('*') || code.starts_with("/*") {
                continue;
            }
            for name in &shared {
                let call = format!("{name}(");
                let is_called = line.match_indices(&call).any(|(start, _)| {
                    let before = line[..start].chars().next_back();
                    let is_method = line[start..].ends_with(") {") && code.starts_with(&call);
                    !is_method && !before.is_some_and(|c| c.is_alphanumeric() || c == '.')
                });
                let is_own = ["function", "class", "const", "let"]
                    .iter()
                    .any(|keyword| text.contains(&format!("{keyword} {name}")));
                assert!(
                    !is_called || is_own || imported.contains(name),
                    "{script}:{} calls `{name}` and does not import it",
                    at + 1
                );
            }
        }
    }
    let spaces = scripts.iter().position(|name| name == "spaces.js").unwrap();
    let from_api = "import { address, get, getPage, post, remove, segment } from './api.js';";
    assert!(texts[spaces].contains(from_api));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scheduler_hosts_a_night_on_the_spaces_page() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            let space = json!({
                "space_id": "cantina",
                "node_id": "node-1",
                "name": "Cantina",
                "scene_id": "classic/cantina_s01",
                "schedulers": ["mirren"],
                "opening": "scheduled",
                "access": { "kind": "public" },
            });
            config.spaces = vec![serde_json::from_value(space).unwrap()];
        },
        |app| app.spaces = app.live.clone(),
    )
    .await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    // Two days after the clock of the Platform.
    let arguments = [&cookies(&mirren), "2027-01-17"];
    run_page(&platform, "host_a_night.mjs", &arguments).await;
}

/// The galaxy lacks one pack, and its clients have to have the right version of another.
#[tokio::test(flavor = "multi_thread")]
async fn a_room_names_what_the_galaxy_and_what_the_game_lacks() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            let space = |space_id: &str, access: Value| {
                let space = json!({
                    "space_id": space_id,
                    "node_id": "node-1",
                    "name": space_id,
                    "scene_id": "classic/cantina_s01",
                    "opening": "always",
                    "access": access,
                });
                serde_json::from_value(space).unwrap()
            };
            let guild = json!({ "kind": "guild", "slug": "the-long-table" });
            config.spaces = vec![
                space("theatre", json!({ "kind": "public" })),
                space("den", guild),
            ];
        },
        |app| app.spaces = app.live.clone(),
    )
    .await;
    let classic = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    let requirements = SpaceRequirements::new(
        [SYS_SPATIAL_V1, "sg.server.script.dance.v1"],
        [
            classic.with_catalog_hash("sha256:0123"),
            AssetPackRequirement::local("sg.shared.assets.stage.v1"),
        ],
    );
    let hosted = ["theatre", "den"].map(|space_id| HostedSpace {
        space_id: space_id.into(),
        scene_id: "classic/cantina_s01".into(),
        visitors: 0,
        max_visitors: 50,
        galaxies: Default::default(),
        requirements: requirements.clone(),
        present: Default::default(),
    });
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: "boot".into(),
        seq: 1,
        sent_at_unix: START,
        spaces: hosted.into(),
    };
    platform.app.live.accept(heartbeat, START).unwrap();
    let allow = Some(Rule::Allow);
    let store = &platform.app.store;
    store
        .set_rule("lowlight", Choice::Entry, "theatre", allow)
        .unwrap();
    // This galaxy has everything, and still lets nobody in.
    let support = GalaxySupport::new(
        [SYS_SPATIAL_V1, "sg.server.script.dance.v1"],
        [ASSETS_CLASSIC_BASE_V1, "sg.shared.assets.stage.v1"],
    );
    store.set_support("emberwake", &support).unwrap();
    let mut brannoc = platform.browser();
    brannoc.sign_up("brannoc").await;
    run_page(&platform, "missing_support.mjs", &[&cookies(&brannoc)]).await;
}

/// Signs in by mail, chooses a handle, links in the game, unlinks and links again, and adds and
/// removes a way to sign in.
#[tokio::test(flavor = "multi_thread")]
async fn a_player_signs_in_and_links_on_the_passport_page() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        // Passkeys need a site with a name.
        |config| config.public_url = config.public_url.replace("127.0.0.1", "localhost"),
        |_| {},
    )
    .await;
    let folder = TempDir::new();
    let inbox = folder.path("code");
    let deliver = async {
        loop {
            if let Some(code) = platform.mail.latest_code("mirren@example.org") {
                std::fs::write(&inbox, code).unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let token = platform.adapter_token("lowlight");
    let arguments = [inbox.to_str().unwrap(), &token];
    tokio::select! {
        () = run_page(&platform, "sign_in_and_link.mjs", &arguments) => {}
        () = deliver => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_answer_never_replaces_a_newer_one() {
    let platform = TestPlatform::start().await;
    run_page(&platform, "late_answers.mjs", &[]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_directory_keeps_the_interest_that_a_link_brought() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    for listing in [
        json!({"kind": "guild", "name": "Harbor fair", "tags": ["lowlight/harbor-days", "crafting"]}),
        json!({"kind": "guild", "name": "Tide fair", "tags": ["tidewater/harbor-days"]}),
        json!({"kind": "guild", "name": "Makers", "tags": ["crafting"]}),
        json!({
            "kind": "discord", "name": "Crawl", "invite_url": "https://discord.gg/crawl",
            "galaxies": ["tidewater"],
        }),
    ] {
        let answer = mirren.post("/api/v1/communities", listing).await;
        assert!(answer.status.is_success(), "{}", answer.body);
    }
    platform.link(&mirren, "lowlight", "501", "Mirren Vos");
    mirren.show("Mirren Vos", true).await;
    let choice = json!({
        "published": true, "discoverable": true, "interests": ["lowlight/harbor-days", "crafting"],
    });
    mirren.patch("/api/v1/me/passport", choice).await.ok();
    run_page(&platform, "find_communities.mjs", &[]).await;
}
