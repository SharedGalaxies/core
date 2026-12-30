//! The running service: what handlers share, and what every request and response goes through.

use std::fmt;
use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, MatchedPath, Request};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{from_fn, Next};
use axum::response::Response;
use axum::Router;
use sg_platform_api::{ChapterDirectory, SpaceDirectory, StoreError, MAX_REQUEST_BYTES};
use sg_space::AdapterTokenVerifier;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::auth::Speaker;
use crate::config::{Config, Secrets};
use crate::error::ApiError;
use crate::live::LiveSpaces;
use crate::mail::{EmailAddress, MailSender, Sendmail};
use crate::oauth::{self, OriginClient};
use crate::passkey::Site;
use crate::routes;
use crate::store::{SqliteStore, Store};
use crate::throttle::Throttle;

/// How often each of these can be done in ten minutes, and for how many players or addresses that is
/// remembered.
const WINDOW_SECS: u64 = 10 * 60;
const MAIL_ATTEMPTS: u32 = 5;
const LINK_CODES: u32 = 20;
/// The codes are too long to guess at this rate, even with many of them out at once.
const CLAIMS_BY_CHARACTER: u32 = 20;
const CLAIMS_BY_GALAXY: u32 = 3_000;
const MAX_REMEMBERED: usize = 10_000;
/// How long requests in progress may take to finish at shutdown.
const DRAIN: Duration = Duration::from_secs(5);

const CONTENT_SECURITY_POLICY: HeaderValue = HeaderValue::from_static(
    "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
     img-src 'self' data:; connect-src 'self'; form-action 'self'; base-uri 'none'; \
     frame-ancestors 'none'",
);

/// Seconds since the Unix epoch. Tests bring their own.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> u64 + Send + Sync>);

impl Clock {
    pub fn new(now: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    pub fn system() -> Self {
        Self::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs())
        })
    }

    pub fn now(&self) -> u64 {
        (self.0)()
    }
}

impl fmt::Debug for Clock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Clock({})", self.now())
    }
}

/// What handlers share. The fields are open so that tests and pages can put
/// [`Fixtures`](crate::fixtures::Fixtures) in the place of a surface.
pub struct App {
    pub config: Arc<Config>,
    pub secrets: Secrets,
    pub clock: Clock,
    pub store: Arc<dyn Store>,
    pub adapter_tokens: AdapterTokenVerifier,
    pub origins: OriginClient,
    pub live: Arc<LiveSpaces>,
    pub spaces: Arc<dyn SpaceDirectory>,
    pub chapters: Arc<dyn ChapterDirectory>,
    /// Without one, nobody can sign in by email.
    pub mail: Option<Arc<dyn MailSender>>,
    /// Without one, browsers make no passkeys for this address.
    pub passkeys: Option<Site>,
    /// By the address that is written to.
    pub mails: Throttle<EmailAddress>,
    /// By account.
    pub link_codes: Throttle<String>,
    /// By galaxy and character.
    pub claims: Throttle<(String, String)>,
    /// By galaxy.
    pub galaxy_claims: Throttle<String>,
}

pub type AppState = Arc<App>;

impl App {
    /// `config` must have passed [`Config::check`].
    pub fn new(config: Config, secrets: Secrets, store: SqliteStore, clock: Clock) -> Self {
        let config = Arc::new(config);
        let store = Arc::new(store.with_clock(clock.clone()));
        let live = Arc::new(LiveSpaces::new(config.clone(), store.clone()));
        let mail = config.email.as_ref().map(|email| {
            Arc::new(Sendmail {
                program: email.sendmail.clone(),
                from: email.from.clone(),
            }) as Arc<dyn MailSender>
        });
        Self {
            adapter_tokens: config.adapter_token_verifier(),
            origins: OriginClient::new(oauth::TIMEOUT),
            mail,
            passkeys: Site::of(&config.public_url),
            mails: Throttle::new(MAIL_ATTEMPTS, WINDOW_SECS, MAX_REMEMBERED),
            link_codes: Throttle::new(LINK_CODES, WINDOW_SECS, MAX_REMEMBERED),
            claims: Throttle::new(CLAIMS_BY_CHARACTER, WINDOW_SECS, MAX_REMEMBERED),
            galaxy_claims: Throttle::new(CLAIMS_BY_GALAXY, WINDOW_SECS, MAX_REMEMBERED),
            config,
            secrets,
            clock,
            live: live.clone(),
            spaces: live,
            chapters: store.clone(),
            store,
        }
    }

    /// Runs `work` on a thread that may block, as storage does.
    pub async fn db<T: Send + 'static>(
        &self,
        work: impl FnOnce(&dyn Store) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let store = self.store.clone();
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        match tokio::task::spawn_blocking(move || {
            tracing::dispatcher::with_default(&dispatch, || work(&*store))
        })
        .await
        {
            Ok(result) => Ok(result?),
            Err(error) => Err(StoreError(error.to_string()).into()),
        }
    }
}

/// Every route with what applies to all of them.
pub fn router(app: AppState) -> Router {
    routes::all(app.clone())
        .into_router()
        .fallback(async || ApiError::not_found())
        .method_not_allowed_fallback(async || {
            ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "This cannot be done here.",
            )
        })
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .layer(from_fn(log_and_protect))
        .with_state(app)
}

/// Logs route, status, duration and the galaxy or node behind a request. Paths are logged as their
/// pattern and queries not at all, since both can hold IDs, handles and authorization codes.
async fn log_and_protect(mut request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let route = request.extensions().get::<MatchedPath>().cloned();
    let speaker = Speaker::default();
    request.extensions_mut().insert(speaker.clone());
    let mut response = next.run(request).await;
    let route = route.as_ref().map_or("-", MatchedPath::as_str);
    let (status, ms) = (
        response.status().as_u16(),
        started.elapsed().as_millis() as u64,
    );
    let speaker = speaker.id();
    if route == routes::SYNC_PATH && response.status().is_success() {
        tracing::debug!(%method, route, status, ms, speaker, "request");
    } else {
        tracing::info!(%method, route, status, ms, speaker, "request");
    }
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    response
}

/// Serves until `shutdown` completes, and then for as long as open requests need, within limits.
/// Before the first request, the store learns who the schedulers in the configuration are.
pub async fn serve(
    listener: TcpListener,
    app: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let config = app.config.clone();
    let unbound = app
        .db(move |store| store.reconcile_schedulers(&config.schedulers()))
        .await
        .map_err(|error| io::Error::other(format!("{error:?}")))?;
    for handle in unbound {
        tracing::warn!(
            handle,
            "this scheduler cannot add dates until `sg-platform bind-scheduler` confirms its account"
        );
    }
    let (stopping, stopped) = oneshot::channel();
    let service = router(app).into_make_service();
    let server = axum::serve(listener, service).with_graceful_shutdown(async move {
        shutdown.await;
        let _ = stopping.send(());
    });
    tokio::select! {
        result = server => result,
        () = async {
            let _ = stopped.await;
            tokio::time::sleep(DRAIN).await;
        } => Ok(()),
    }
}
