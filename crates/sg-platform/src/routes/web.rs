//! The web app: static pages, one stylesheet and small scripts, all inside the binary.
//!
//! A page is the same bytes for everyone, whichever handle or community its address names. What it
//! shows comes from the public API, in the browser, so nothing here can leak a hidden character or
//! carry somebody's text as markup.

use std::sync::LazyLock;

use axum::http::header;
use axum::response::{IntoResponse, Redirect, Response};

use super::{Caller, Routes};

/// A Platform with this audience runs on invented content, and every page says so. `.localhost` is
/// reserved, so no Platform that people reach can have it.
pub const DEMO_AUDIENCE: &str = "demo.localhost";

/// Browsers ask again each time, because these change with the binary.
const REVALIDATE: &str = "no-cache";
/// Fonts and their licences do not change.
const A_WEEK: &str = "public, max-age=604800";

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";
const SVG: &str = "image/svg+xml";
const WOFF2: &str = "font/woff2";

struct Asset {
    path: &'static str,
    content_type: &'static str,
    cache: &'static str,
    body: &'static [u8],
}

macro_rules! asset {
    ($file:literal, $content_type:expr, $cache:expr) => {
        Asset {
            path: concat!("/assets/", $file),
            content_type: $content_type,
            cache: $cache,
            body: include_bytes!(concat!("../../web/", $file)),
        }
    };
}

static ASSETS: &[Asset] = &[
    asset!("app.css", CSS, REVALIDATE),
    asset!("favicon.svg", SVG, REVALIDATE),
    asset!("api.js", JS, REVALIDATE),
    asset!("communities.js", JS, REVALIDATE),
    asset!("community.js", JS, REVALIDATE),
    asset!("create-space.js", JS, REVALIDATE),
    asset!("dom.js", JS, REVALIDATE),
    asset!("enter.js", JS, REVALIDATE),
    asset!("galaxies.js", JS, REVALIDATE),
    asset!("holonet.js", JS, REVALIDATE),
    asset!("listing.js", JS, REVALIDATE),
    asset!("my-spaces.js", JS, REVALIDATE),
    asset!("passport.js", JS, REVALIDATE),
    asset!("passport-links.js", JS, REVALIDATE),
    asset!("passport-owner.js", JS, REVALIDATE),
    asset!("passport-sign-in.js", JS, REVALIDATE),
    asset!("passport-view.js", JS, REVALIDATE),
    asset!("shell.js", JS, REVALIDATE),
    asset!("sign-in-methods.js", JS, REVALIDATE),
    asset!("spaces.js", JS, REVALIDATE),
    asset!("standing.js", JS, REVALIDATE),
    asset!("tags.js", JS, REVALIDATE),
    asset!("time.js", JS, REVALIDATE),
    asset!("ui.js", JS, REVALIDATE),
    asset!("window.js", JS, REVALIDATE),
    asset!("fonts/barlow-400.woff2", WOFF2, A_WEEK),
    asset!("fonts/barlow-500.woff2", WOFF2, A_WEEK),
    asset!("fonts/barlow-600.woff2", WOFF2, A_WEEK),
    asset!("fonts/barlow-OFL.txt", TEXT, A_WEEK),
    asset!("fonts/barlow-condensed-500.woff2", WOFF2, A_WEEK),
    asset!("fonts/barlow-condensed-600.woff2", WOFF2, A_WEEK),
    asset!("fonts/barlow-condensed-700.woff2", WOFF2, A_WEEK),
    asset!("fonts/barlow-condensed-OFL.txt", TEXT, A_WEEK),
    asset!("fonts/big-shoulders-display.woff2", WOFF2, A_WEEK),
    asset!("fonts/big-shoulders-display-OFL.txt", TEXT, A_WEEK),
    asset!("fonts/cinzel.woff2", WOFF2, A_WEEK),
    asset!("fonts/cinzel-OFL.txt", TEXT, A_WEEK),
];

struct Page {
    path: &'static str,
    title: &'static str,
    /// The entry of the menu that leads here.
    section: &'static str,
    script: &'static str,
    main: &'static str,
}

static PAGES: [Page; 9] = [
    Page {
        path: "/spaces",
        title: "Shared Spaces",
        section: "spaces",
        script: "spaces.js",
        main: include_str!("../../web/spaces.html"),
    },
    Page {
        path: "/my-spaces",
        title: "My Spaces",
        section: "spaces",
        script: "my-spaces.js",
        main: include_str!("../../web/my-spaces.html"),
    },
    Page {
        path: "/create-space",
        title: "Make a Shared Space",
        section: "spaces",
        script: "create-space.js",
        main: include_str!("../../web/create-space.html"),
    },
    Page {
        path: "/enter",
        title: "Enter a Shared Space",
        section: "spaces",
        script: "enter.js",
        main: include_str!("../../web/enter.html"),
    },
    Page {
        path: "/holonet",
        title: "Holonet",
        section: "holonet",
        script: "holonet.js",
        main: include_str!("../../web/holonet.html"),
    },
    Page {
        path: "/communities",
        title: "Communities",
        section: "communities",
        script: "communities.js",
        main: include_str!("../../web/communities.html"),
    },
    Page {
        path: "/communities/{slug}",
        title: "Community",
        section: "communities",
        script: "community.js",
        main: include_str!("../../web/community.html"),
    },
    Page {
        path: "/passport",
        title: "Passport",
        section: "passport",
        script: "passport.js",
        main: include_str!("../../web/passport.html"),
    },
    Page {
        path: "/passport/{handle}",
        title: "Passport",
        section: "passport",
        script: "passport.js",
        main: include_str!("../../web/passport.html"),
    },
];

const LAYOUT: &str = include_str!("../../web/layout.html");
const DEMO_TAG: &str = r#"<span class="state state--concept">Demo data</span>"#;

/// Every page as it is served, once without and once with the tag of the demo.
static RENDERED: LazyLock<Vec<[String; 2]>> = LazyLock::new(|| {
    PAGES
        .iter()
        .map(|page| ["", DEMO_TAG].map(|tag| render(page, tag)))
        .collect()
});

/// Everything put in comes from this file or `web/`, never from a request or the store.
fn render(page: &Page, demo_tag: &str) -> String {
    let here = format!(r#"data-section="{}""#, page.section);
    LAYOUT
        .replace(&here, &format!(r#"{here} aria-current="page""#))
        .replace("{{title}}", page.title)
        .replace("{{script}}", page.script)
        .replace("{{demo}}", demo_tag)
        .replace("{{main}}", page.main)
}

pub(super) fn routes(routes: Routes) -> Routes {
    let demo = usize::from(routes.app.config.audience == DEMO_AUDIENCE);
    let home = || async { Redirect::to("/spaces") };
    let routes = routes.get("/", Caller::Anyone, home);
    let routes = PAGES
        .iter()
        .zip(RENDERED.iter())
        .fold(routes, |routes, (page, rendered)| {
            let body = rendered[demo].as_bytes();
            let serve = move || async move { file(HTML, REVALIDATE, body) };
            routes.get(page.path, Caller::Anyone, serve)
        });
    ASSETS.iter().fold(routes, |routes, asset| {
        let serve = move || async move { file(asset.content_type, asset.cache, asset.body) };
        routes.get(asset.path, Caller::Anyone, serve)
    })
}

fn file(content_type: &'static str, cache: &'static str, body: &'static [u8]) -> Response {
    let headers = [
        (header::CONTENT_TYPE, content_type),
        (header::CACHE_CONTROL, cache),
    ];
    (headers, body).into_response()
}
