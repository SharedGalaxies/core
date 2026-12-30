//! Every route, by the surface it belongs to.
//!
//! A route is registered with who may call it, and from that follows what a handler could forget:
//! browser writes need the Platform's own `Origin`, public reads never see a cookie, and only public
//! reads may be cached.

use axum::extract::Request;
use axum::handler::Handler;
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{on, MethodFilter};
use axum::Router;

use crate::app::AppState;
use crate::error::ApiError;

mod accounts;
mod admin;
mod communities;
mod creators;
mod galaxies;
mod holonet;
mod links;
mod me_directory;
mod nodes;
mod origin_directory;
mod origin_spaces;
mod passport;
mod people;
mod sign_in;
mod spaces;
mod terminal;
mod web;

pub use nodes::SYNC_PATH;
pub use sign_in::SignInFailure;

/// Who a route is for. The handler still takes the matching extractor from [`crate::auth`], which
/// is what checks the credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// Reads are the same for everyone. Writes, such as signing in, come from the Platform's pages.
    Anyone,
    /// A read that anyone may ask for and that shows more to whoever is entitled to it. So it sees
    /// the cookie, and its answer is nobody else's.
    Reader,
    Player,
    OriginGalaxy,
    Node,
    Operator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteInfo {
    pub method: Method,
    pub path: &'static str,
    pub caller: Caller,
}

/// Collects routes and keeps the list of them.
pub struct Routes {
    app: AppState,
    router: Router<AppState>,
    list: Vec<RouteInfo>,
}

/// The whole API and the web app.
pub fn all(app: AppState) -> Routes {
    let routes = Routes {
        app,
        router: Router::new(),
        list: Vec::new(),
    };
    [
        accounts::routes,
        sign_in::routes,
        passport::routes,
        links::routes,
        galaxies::routes,
        admin::routes,
        communities::routes,
        people::routes,
        holonet::routes,
        me_directory::routes,
        origin_directory::routes,
        spaces::routes,
        creators::routes,
        nodes::routes,
        origin_spaces::routes,
        terminal::routes,
        web::routes,
    ]
    .into_iter()
    .fold(routes, |routes, add| add(routes))
}

impl Routes {
    pub fn list(&self) -> &[RouteInfo] {
        &self.list
    }

    pub fn into_router(self) -> Router<AppState> {
        self.router
    }

    pub fn get<H, T>(self, path: &'static str, caller: Caller, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.add(Method::GET, path, caller, handler)
    }

    pub fn post<H, T>(self, path: &'static str, caller: Caller, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.add(Method::POST, path, caller, handler)
    }

    pub fn put<H, T>(self, path: &'static str, caller: Caller, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.add(Method::PUT, path, caller, handler)
    }

    pub fn patch<H, T>(self, path: &'static str, caller: Caller, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.add(Method::PATCH, path, caller, handler)
    }

    pub fn delete<H, T>(self, path: &'static str, caller: Caller, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        self.add(Method::DELETE, path, caller, handler)
    }

    fn add<H, T>(mut self, method: Method, path: &'static str, caller: Caller, handler: H) -> Self
    where
        H: Handler<T, AppState>,
        T: 'static,
    {
        let policy = Policy {
            reads: method == Method::GET,
            caller,
            own_origin: HeaderValue::from_str(&self.app.config.public_url)
                .expect("a checked URL is ASCII"),
        };
        let filter = MethodFilter::try_from(method.clone()).expect("a standard method");
        let route = on(filter, handler).route_layer(from_fn(move |request, next| {
            enforce(policy.clone(), request, next)
        }));
        self.router = self.router.route(path, route);
        self.list.push(RouteInfo {
            method,
            path,
            caller,
        });
        self
    }
}

#[derive(Clone)]
struct Policy {
    reads: bool,
    caller: Caller,
    own_origin: HeaderValue,
}

async fn enforce(policy: Policy, mut request: Request, next: Next) -> Response {
    let from_browser = matches!(
        policy.caller,
        Caller::Anyone | Caller::Reader | Caller::Player
    );
    let public_read = policy.reads && policy.caller == Caller::Anyone;
    if public_read {
        request.headers_mut().remove(header::COOKIE);
    }
    let origin = request.headers().get(header::ORIGIN);
    let foreign = from_browser && !policy.reads && origin != Some(&policy.own_origin);
    let mut response = if foreign {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "wrong_origin",
            "This request did not come from the Platform's own pages.",
        )
        .into_response()
    } else {
        next.run(request).await
    };
    if !public_read {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}
