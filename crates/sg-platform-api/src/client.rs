//! HTTP client for Origin Adapters and Shared Core nodes.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use reqwest::{redirect, Method, RequestBuilder, Response, Url};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::hosting::{NodeSync, SyncAnswer, SyncReport};
use crate::{
    signed, ClientError, ErrorBody, ErrorDetail, Galaxy, HeartbeatReport, LinkClaim, LinkClaimed,
    Listing, NodeHeartbeat, Page, Person, SpaceRow, Story, Tag, VisitGrant, VisitRequest,
    NEXT_PAGE_HEADER,
};

const TIMEOUT: Duration = Duration::from_secs(10);
/// Longest answer that is read.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;

/// Most pages of Shared Spaces that are read. A Platform with more would not end.
const MAX_SPACE_PAGES: usize = 100;

/// Which listings to ask for. An empty field does not filter.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ListingQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub galaxy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// [`Page::next`] of the page before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// Which people to ask for. An empty field does not filter.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct PeopleQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Someone who shows a character of this galaxy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub galaxy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// [`Page::next`] of the page before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// Which stories to ask for. An empty field does not filter.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct StoryQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub galaxy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub community: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// [`Page::next`] of the page before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

/// Calls one Platform. It follows no redirects, uses no proxy and speaks plaintext only to this
/// host, so a credential reaches nobody but the Platform it is meant for.
#[derive(Clone)]
pub struct PlatformClient {
    http: reqwest::Client,
    base: Url,
    galaxy: Option<GalaxyCredential>,
}

#[derive(Clone)]
struct GalaxyCredential {
    galaxy_id: String,
    adapter_token: String,
}

impl fmt::Debug for PlatformClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlatformClient")
            .field("base", &self.base.as_str())
            .field("galaxy_id", &self.galaxy.as_ref().map(|g| &g.galaxy_id))
            .finish_non_exhaustive()
    }
}

impl PlatformClient {
    /// `url` is the Platform's `public_url`.
    pub fn new(url: &str) -> Result<Self, ClientError> {
        let base = Url::parse(url).map_err(|_| ClientError::InvalidUrl)?;
        let bare = base.path() == "/"
            && base.query().is_none()
            && base.fragment().is_none()
            && base.username().is_empty()
            && base.password().is_none();
        if !bare || !(base.scheme() == "https" || base.scheme() == "http" && is_loopback(&base)) {
            return Err(ClientError::InvalidUrl);
        }
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| ClientError::Unreachable)?;
        Ok(Self {
            http,
            base,
            galaxy: None,
        })
    }

    /// Speaks for `galaxy_id` where the Platform asks who is calling. `adapter_token` is an
    /// `sg-adapter-v2` token its Origin Galaxy signed for the Platform's audience.
    pub fn with_adapter_token(
        mut self,
        galaxy_id: impl Into<String>,
        adapter_token: impl Into<String>,
    ) -> Self {
        self.galaxy = Some(GalaxyCredential {
            galaxy_id: galaxy_id.into(),
            adapter_token: adapter_token.into(),
        });
        self
    }

    pub async fn galaxies(&self) -> Result<Vec<Galaxy>, ClientError> {
        json(send(self.get(&["galaxies"])).await?).await
    }

    pub async fn tags(&self) -> Result<Vec<Tag>, ClientError> {
        json(send(self.get(&["tags"])).await?).await
    }

    pub async fn communities(&self, query: &ListingQuery) -> Result<Page<Listing>, ClientError> {
        page(send(self.get(&["communities"]).query(query)).await?).await
    }

    pub async fn community(&self, slug: &str) -> Result<Listing, ClientError> {
        json(send(self.get(&["communities", slug])).await?).await
    }

    /// The players who chose to be found.
    pub async fn people(&self, query: &PeopleQuery) -> Result<Page<Person>, ClientError> {
        page(send(self.get(&["people"]).query(query)).await?).await
    }

    pub async fn holonet(&self, query: &StoryQuery) -> Result<Page<Story>, ClientError> {
        page(send(self.get(&["holonet"]).query(query)).await?).await
    }

    /// Every Shared Space that the website lists. With `galaxy_id`, each says whether that galaxy
    /// can enter.
    pub async fn spaces(&self, galaxy_id: Option<&str>) -> Result<Vec<SpaceRow>, ClientError> {
        let galaxy: Vec<_> = galaxy_id.map(|id| ("galaxy", id)).into_iter().collect();
        self.space_pages(|| self.get(&["spaces"]).query(&galaxy))
            .await
    }

    /// Every Shared Space that the galaxy lets its terminals show, listed on the website or not.
    /// Needs [`Self::with_adapter_token`], which says what galaxy that is.
    pub async fn terminal_spaces(&self) -> Result<Vec<SpaceRow>, ClientError> {
        let request = || self.for_galaxy(self.get(&["origin", "terminal", "spaces"]));
        self.space_pages(request).await
    }

    async fn space_pages(
        &self,
        first: impl Fn() -> RequestBuilder,
    ) -> Result<Vec<SpaceRow>, ClientError> {
        let mut spaces: Vec<SpaceRow> = Vec::new();
        let mut before: Option<String> = None;
        for _ in 0..MAX_SPACE_PAGES {
            let request = first().query(&before.map(|before| [("before", before)]));
            let page: Page<SpaceRow> = page(send(request).await?).await?;
            // A Space that is on two pages counts once, as the later one has it.
            for space in page.items {
                match spaces.iter_mut().find(|s| s.space_id == space.space_id) {
                    Some(known) => *known = space,
                    None => spaces.push(space),
                }
            }
            if page.next.is_none() {
                return Ok(spaces);
            }
            before = page.next;
        }
        Err(ClientError::Unreadable)
    }

    pub async fn space(&self, space_id: &str) -> Result<SpaceRow, ClientError> {
        json(send(self.get(&["spaces", space_id])).await?).await
    }

    /// Asks for permission to enter a Shared Space once. Needs [`Self::with_adapter_token`].
    pub async fn visit_token(
        &self,
        space_id: &str,
        request: &VisitRequest,
    ) -> Result<VisitGrant, ClientError> {
        let path = ["spaces", space_id, "visit-token"];
        let call = self.for_galaxy(self.request(Method::POST, &path).json(request));
        json(send(call).await?).await
    }

    /// Links a character to the Platform Account that a Link Code was made for, after its player
    /// entered the code in the game. Needs [`Self::with_adapter_token`].
    pub async fn claim_link(&self, claim: &LinkClaim) -> Result<LinkClaimed, ClientError> {
        let path = ["origin", "link-claim"];
        let call = self.for_galaxy(self.request(Method::POST, &path).json(claim));
        json(send(call).await?).await
    }

    /// Reports what a Shared Core node hosts. The signature is the node's credential.
    pub async fn heartbeat(
        &self,
        key: &ed25519_dalek::SigningKey,
        heartbeat: &NodeHeartbeat,
    ) -> Result<(), ClientError> {
        let report = HeartbeatReport {
            heartbeat: signed::seal(key, heartbeat),
        };
        let path = ["nodes", &heartbeat.node_id, "heartbeat"];
        send(self.request(Method::POST, &path).json(&report)).await?;
        Ok(())
    }

    /// Says how the creators' Spaces of a Shared Core node are doing, and asks which ones it should host.
    /// The signature is the node's credential.
    pub async fn sync_spaces(
        &self,
        key: &ed25519_dalek::SigningKey,
        sync: &NodeSync,
    ) -> Result<SyncAnswer, ClientError> {
        let report = SyncReport {
            sync: signed::seal(key, sync),
        };
        let path = ["nodes", &sync.node_id, "spaces"];
        json(send(self.request(Method::POST, &path).json(&report)).await?).await
    }

    /// Shows the adapter token, if there is one.
    fn for_galaxy(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.galaxy {
            Some(galaxy) => request
                .bearer_auth(&galaxy.adapter_token)
                .header("SG-Origin-Galaxy", &galaxy.galaxy_id),
            None => request,
        }
    }

    fn get(&self, path: &[&str]) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    /// Path segments are percent-encoded, so an ID cannot lead to another route.
    fn request(&self, method: Method, path: &[&str]) -> RequestBuilder {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("an http URL has a path")
            .clear()
            .extend(["api", "v1"])
            .extend(path);
        self.http.request(method, url)
    }
}

/// Whether the URL's host is this host, which is the only place plaintext may go.
pub fn is_loopback(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host == "localhost" || host.parse().is_ok_and(|ip: IpAddr| ip.is_loopback())
}

async fn send(request: RequestBuilder) -> Result<Response, ClientError> {
    let response = request.send().await.map_err(|_| ClientError::Unreachable)?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let error = match json::<ErrorBody>(response).await {
        Ok(body) => body.error,
        Err(_) => ErrorDetail {
            code: "unknown".to_owned(),
            message: "no explanation was given".to_owned(),
            details: None,
        },
    };
    Err(ClientError::Refused {
        status: status.as_u16(),
        error,
    })
}

async fn page<T: DeserializeOwned>(response: Response) -> Result<Page<T>, ClientError> {
    let next = response
        .headers()
        .get(NEXT_PAGE_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let items = json(response).await?;
    Ok(Page { items, next })
}

async fn json<T: DeserializeOwned>(mut response: Response) -> Result<T, ClientError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ClientError::Unreachable)?
    {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(ClientError::Unreadable);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ClientError::Unreadable)
}
