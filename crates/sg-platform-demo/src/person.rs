//! Somebody with a browser: keeps an RFC 6265 host-scoped cookie jar, names the page's origin
//! and follows links by hand.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{ensure, Context, Result};
use reqwest::header::{COOKIE, LOCATION, ORIGIN, SET_COOKIE};
use reqwest::{redirect, Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use sg_platform::mail::CapturedMail;
use sg_platform_api::OwnerPassport;

pub struct Person {
    http: reqwest::Client,
    platform: String,
    /// RFC 6265 host-only cookie jar keyed by `(host, cookie_name)` — intentionally ignoring port
    /// so tests catch cross-port cookie leakage when two services share a hostname.
    cookies: BTreeMap<String, BTreeMap<String, String>>,
}

impl fmt::Debug for Person {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Person")
            .field("platform", &self.platform)
            .field("cookie_hosts", &self.cookies.len())
            .finish_non_exhaustive()
    }
}

pub struct Answer {
    pub status: StatusCode,
    pub location: Option<String>,
    pub body: String,
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let location = self
            .location
            .as_deref()
            .map(|url| url.split('?').next().unwrap_or(url));
        f.debug_struct("Answer")
            .field("status", &self.status)
            .field("location", &location)
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

impl Answer {
    pub fn ok(self) -> Result<Self> {
        ensure!(self.status.is_success(), "{}: {}", self.status, self.body);
        Ok(self)
    }

    pub fn json<T: DeserializeOwned>(self) -> Result<T> {
        let answer = self.ok()?;
        serde_json::from_str(&answer.body).with_context(|| answer.body.clone())
    }
}

impl Person {
    /// Somebody who has never been on this Platform.
    pub fn new(platform: &str) -> Result<Self> {
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Self {
            http,
            platform: platform.to_owned(),
            cookies: BTreeMap::new(),
        })
    }

    fn cookie_header_for(&self, url: &str) -> Result<Option<String>> {
        let host = cookie_host(url)?;
        let Some(jar) = self.cookies.get(&host) else {
            return Ok(None);
        };
        if jar.is_empty() {
            return Ok(None);
        }
        let cookies: Vec<String> = jar
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        Ok(Some(cookies.join("; ")))
    }

    fn record_cookies(&mut self, url: &str, response: &reqwest::Response) -> Result<()> {
        let host = cookie_host(url)?;
        for cookie in response.headers().get_all(SET_COOKIE) {
            let pair = cookie.to_str()?.split(';').next().unwrap_or_default();
            if let Some((name, value)) = pair.split_once('=') {
                let jar = self.cookies.entry(host.clone()).or_default();
                if value.is_empty() {
                    jar.remove(name);
                } else {
                    jar.insert(name.to_owned(), value.to_owned());
                }
            }
        }
        Ok(())
    }

    pub async fn send(&mut self, method: Method, path: &str, body: Value) -> Result<Answer> {
        let url = format!("{}{path}", self.platform);
        let mut request = self.http.request(method.clone(), &url);
        if method != Method::GET {
            request = request.header(ORIGIN, &self.platform);
        }
        if let Some(header) = self.cookie_header_for(&url)? {
            request = request.header(COOKIE, header);
        }
        if !body.is_null() {
            request = request.json(&body);
        }
        let response = request.send().await?;
        self.record_cookies(&url, &response)?;
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|location| Some(location.to_str().ok()?.to_owned()));
        Ok(Answer {
            status: response.status(),
            location,
            body: response.text().await?,
        })
    }

    pub async fn get(&mut self, path: &str) -> Result<Answer> {
        self.send(Method::GET, path, Value::Null).await
    }

    pub async fn post(&mut self, path: &str, body: Value) -> Result<Answer> {
        self.send(Method::POST, path, body).await?.ok()
    }

    pub async fn put(&mut self, path: &str, body: Value) -> Result<Answer> {
        self.send(Method::PUT, path, body).await?.ok()
    }

    /// Changes one's own Passport.
    pub async fn edit(&mut self, edit: Value) -> Result<Answer> {
        self.send(Method::PATCH, "/api/v1/me/passport", edit)
            .await?
            .ok()
    }

    /// Proves an email address, `<name>@example.org`, with the mail that the Platform sends there.
    /// Returns what comes of it: `signed_in`, or `choose_handle` for somebody who is new.
    pub async fn sign_in(&mut self, mail: &CapturedMail, name: &str) -> Result<String> {
        let address = format!("{name}@example.org");
        let start = json!({ "method": "email", "address": address });
        self.post("/api/v1/sign-in", start).await?;
        let code = mail.latest_code(&address).context("no mail came")?;
        let finish = json!({ "method": "email", "code": code });
        let done = self.post("/api/v1/sign-in/finish", finish).await?;
        let done: Value = done.json()?;
        Ok(done["outcome"].as_str().context("no outcome")?.to_owned())
    }

    /// Creates an account that is signed in to by email.
    pub async fn sign_up(&mut self, mail: &CapturedMail, handle: &str, name: &str) -> Result<()> {
        let outcome = self.sign_in(mail, handle).await?;
        ensure!(outcome == "choose_handle", "{handle} is not new");
        self.create_account(handle, name).await
    }

    /// Makes an account of the sign-in that is held for this browser.
    pub async fn create_account(&mut self, handle: &str, name: &str) -> Result<()> {
        let held: Value = self.get("/api/v1/sign-in/held").await?.json()?;
        let account = json!({ "held_id": held["held_id"], "handle": handle, "display_name": name });
        self.post("/api/v1/accounts", account).await?;
        Ok(())
    }

    /// Starts something at `path` that goes on at a provider or a galaxy, answers the form there
    /// with `fields` and comes back. Returns where the Platform leads then.
    pub async fn go_through(
        &mut self,
        path: &str,
        start: Value,
        fields: &[(&str, &str)],
    ) -> Result<String> {
        let started: Value = self.post(path, start).await?.json()?;
        let page = started["authorize_url"].as_str().context("no address")?;
        self.answer_form(page, fields).await
    }

    /// The `Cookie` header that this browser sends to the Platform.
    pub fn cookies(&self) -> Result<String> {
        let cookies = self.cookie_header_for(&self.platform)?;
        cookies.context("no cookies")
    }

    pub async fn passport(&mut self) -> Result<OwnerPassport> {
        self.get("/api/v1/me/passport").await?.json()
    }

    /// Links a galaxy by consent: goes to its page, signs in as `player`, ticks the characters with
    /// these IDs, allows it and comes back. Returns where the Platform leads then.
    pub async fn link(
        &mut self,
        galaxy_id: &str,
        player: &str,
        characters: &[&str],
    ) -> Result<String> {
        let mut fields = vec![("player", player), ("decision", "allow")];
        fields.extend(characters.iter().map(|id| ("character", *id)));
        let start = json!({ "galaxy_id": galaxy_id });
        self.go_through("/api/v1/me/links", start, &fields).await
    }

    async fn answer_form(&mut self, page: &str, fields: &[(&str, &str)]) -> Result<String> {
        // Send any cookies matching the destination host per RFC 6265 (port-insensitive).
        // Because the Platform and Mock Origin use distinct loopback hostnames, the Platform's
        // session cookie is not sent to the Origin Galaxy.
        let mut get_page = self.http.get(page);
        if let Some(header) = self.cookie_header_for(page)? {
            get_page = get_page.header(COOKIE, header);
        }
        let page_response = get_page.send().await?;
        self.record_cookies(page, &page_response)?;
        let html = page_response.text().await?;
        let request = html
            .split_once("name=\"request\" value=\"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .with_context(|| format!("no form: {html}"))?
            .0;
        let form = [&[("request", request)], fields].concat();
        let (action, _) = page.split_once('?').context("no query")?;
        let mut post_decision = self.http.post(action).form(&form);
        if let Some(header) = self.cookie_header_for(action)? {
            post_decision = post_decision.header(COOKIE, header);
        }
        let decided = post_decision.send().await?;
        self.record_cookies(action, &decided)?;
        let back = decided
            .headers()
            .get(LOCATION)
            .context("the player is not sent back")?
            .to_str()?;
        let path = back
            .strip_prefix(&self.platform)
            .with_context(|| format!("sent to {back}"))?
            .to_owned();
        self.get(&path).await?.location.context("no page after it")
    }

    /// Shows or hides one of one's characters.
    pub async fn show(&mut self, name: &str, public: bool) -> Result<()> {
        let passport = self.passport().await?;
        let character = passport
            .characters
            .iter()
            .find(|owned| owned.character.name == name)
            .with_context(|| format!("no character called {name}"))?;
        let id = &character.character.shell_id;
        let path = format!("/api/v1/me/characters/{id}/visibility");
        self.put(&path, json!({ "public": public })).await?;
        Ok(())
    }

    /// Returns whether this browser's RFC 6265 cookie jar would send any cookie to `url`.
    pub fn has_cookies_for(&self, url: &str) -> Result<bool> {
        Ok(self.cookie_header_for(url)?.is_some())
    }
}

fn cookie_host(url: &str) -> Result<String> {
    let parsed = Url::parse(url).with_context(|| format!("invalid URL `{url}`"))?;
    let host = parsed
        .host_str()
        .with_context(|| format!("URL `{url}` has no host"))?;
    Ok(host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_cookies_response_bodies_and_location_queries() {
        let mut person = Person::new("http://127.0.0.1:7800").unwrap();
        person
            .cookies
            .entry("127.0.0.1".into())
            .or_default()
            .insert("sg_session".into(), "SESSION_COOKIE_SECRET".into());
        let person_debug = format!("{person:?}");
        assert!(!person_debug.contains("SESSION_COOKIE_SECRET"));
        assert!(!person_debug.contains("sg_session"));

        let answer = Answer {
            status: StatusCode::FOUND,
            location: Some(
                "http://127.0.0.1:7800/link/lowlight/callback?code=OAUTH_CODE_SECRET&state=STATE_SECRET"
                    .into(),
            ),
            body: r#"{"code":"LINK_CODE_SECRET"}"#.into(),
        };
        let answer_debug = format!("{answer:?}");
        assert!(answer_debug.contains("/link/lowlight/callback"));
        assert!(!answer_debug.contains("OAUTH_CODE_SECRET"));
        assert!(!answer_debug.contains("STATE_SECRET"));
        assert!(!answer_debug.contains("LINK_CODE_SECRET"));

        // RFC 6265 cookie matching is port-insensitive on the same host, and isolated across hosts.
        assert!(person
            .has_cookies_for("http://127.0.0.1:9999/oauth/authorize")
            .unwrap());
        assert!(!person
            .has_cookies_for("http://localhost:9999/oauth/authorize")
            .unwrap());
    }
}
