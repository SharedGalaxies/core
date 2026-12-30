//! Who is calling: a player by session cookie, an Origin Galaxy by adapter token, the Platform's
//! operator by bearer token. Every secret is stored only as a hash and hidden from `Debug`.

use std::fmt;
use std::sync::{Arc, OnceLock};

use axum::extract::FromRequestParts;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::app::AppState;
use crate::error::ApiError;

/// How long a session lasts.
pub const SESSION_SECS: u64 = 30 * 24 * 60 * 60;

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

/// 128 random bits for an ID that says nothing about what it names or how many there are.
pub fn random_id() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes::<16>())
}

/// 256 random bits for a credential.
pub fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes::<32>())
}

/// SHA-256 of a random credential, which is all that is stored of it. Never use this for anything
/// people choose themselves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TokenHash([u8; 32]);

impl TokenHash {
    pub fn of(token: &str) -> Self {
        Self(Sha256::digest(token.as_bytes()).into())
    }

    pub fn from_bytes(hash: [u8; 32]) -> Self {
        Self(hash)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenHash(..)")
    }
}

/// 40 random bits in Base32, for people to type within minutes. Whatever takes one limits how often
/// it can be tried.
#[derive(Clone, PartialEq, Eq)]
pub struct ShortCode(String);

const SHORT_CODE_CHARS: usize = 8;

impl ShortCode {
    pub fn generate() -> Self {
        // 32 divides 256, so every character is equally likely.
        let characters = random_bytes::<SHORT_CODE_CHARS>();
        let characters = characters.iter();
        Self(
            characters
                .map(|byte| char::from(BASE32[usize::from(byte % 32)]))
                .collect(),
        )
    }

    /// Reads what somebody typed, with or without `prefix`, in any case and grouping. Digits that
    /// no code has are taken for the letters they look like.
    pub fn parse(typed: &str, prefix: &str) -> Option<Self> {
        let plain: String = typed
            .chars()
            .filter(|character| !character.is_whitespace() && *character != '-')
            .map(|character| match character.to_ascii_uppercase() {
                '0' => 'O',
                '1' => 'I',
                '8' => 'B',
                other => other,
            })
            .collect();
        let code = match plain.strip_prefix(prefix) {
            Some(code) if code.len() == SHORT_CODE_CHARS => code,
            _ => &plain,
        };
        let fits =
            code.len() == SHORT_CODE_CHARS && code.bytes().all(|byte| BASE32.contains(&byte));
        fits.then(|| Self(code.to_owned()))
    }

    /// `ABCD-EFGH`
    pub fn grouped(&self) -> String {
        let (left, right) = self.0.split_at(SHORT_CODE_CHARS / 2);
        format!("{left}-{right}")
    }

    pub fn hash(&self) -> TokenHash {
        TokenHash::of(&self.0)
    }

    /// A hash that cannot be searched for without knowing `browser` as well.
    pub fn hash_for(&self, browser: &str) -> TokenHash {
        TokenHash::of(&format!("{browser}.{}", self.0))
    }
}

impl fmt::Debug for ShortCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShortCode(..)")
    }
}

pub fn is_handle(text: &str) -> bool {
    (3..=24).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// How long a browser has to finish a sign-in, and then again to choose a handle.
pub const SIGN_IN_SECS: u64 = 10 * 60;

/// The Platform's two cookies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cookie {
    /// Who is signed in.
    Session,
    /// Which browser started to sign in, so that nobody can finish it in another one.
    SignIn,
}

impl Cookie {
    /// The prefix makes browsers refuse it from any other host or over plaintext, so it is for HTTPS
    /// only.
    fn name(self, https: bool) -> &'static str {
        match (self, https) {
            (Self::Session, true) => "__Host-sg_session",
            (Self::Session, false) => "sg_session",
            (Self::SignIn, true) => "__Host-sg_sign_in",
            (Self::SignIn, false) => "sg_sign_in",
        }
    }

    fn max_age(self) -> u64 {
        match self {
            Self::Session => SESSION_SECS,
            Self::SignIn => SIGN_IN_SECS,
        }
    }

    /// `Set-Cookie` with this token, or one that removes the cookie.
    pub fn set(self, https: bool, token: Option<&str>) -> HeaderValue {
        let max_age = token.map_or(0, |_| self.max_age());
        let cookie = format!(
            "{}={}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{}",
            self.name(https),
            token.unwrap_or_default(),
            if https { "; Secure" } else { "" }
        );
        let mut value = HeaderValue::from_str(&cookie).expect("tokens are base64");
        value.set_sensitive(true);
        value
    }

    /// The token that came with a request, whether or not it is good for anything.
    pub fn get(self, headers: &HeaderMap, https: bool) -> Option<&str> {
        headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .find(|(name, _)| *name == self.name(https))
            .map(|(_, token)| token)
    }
}

/// Hash of the session token in the request's cookie, whether or not such a session exists.
pub fn session_hash(headers: &HeaderMap, https: bool) -> Option<TokenHash> {
    Cookie::Session.get(headers, https).map(TokenHash::of)
}

/// The player whose session cookie came with the request.
#[derive(Clone, Debug)]
pub struct Player {
    pub account_id: String,
    pub handle: String,
    pub session: TokenHash,
}

impl FromRequestParts<AppState> for Player {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        Self::signed_in(parts, app).await?.ok_or_else(not_signed_in)
    }
}

impl Player {
    async fn signed_in(parts: &Parts, app: &AppState) -> Result<Option<Self>, ApiError> {
        let Some(session) = session_hash(&parts.headers, app.config.is_https()) else {
            return Ok(None);
        };
        let now = app.clock.now();
        let account = app.db(move |store| store.session(&session, now)).await?;
        Ok(account.map(|account| Self {
            account_id: account.account_id,
            handle: account.handle,
            session,
        }))
    }
}

/// Whoever reads what not everyone may see. This refuses nobody: without a valid credential, the
/// reader is a stranger.
#[derive(Clone, Debug)]
pub enum Reader {
    Stranger,
    Player(Player),
    Operator,
}

impl FromRequestParts<AppState> for Reader {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        if is_operator(&parts.headers, app) {
            return Ok(Self::Operator);
        }
        let player = Player::signed_in(parts, app).await?;
        Ok(player.map_or(Self::Stranger, Self::Player))
    }
}

pub(crate) fn not_signed_in() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "not_signed_in",
        "Sign in to do this.",
    )
}

/// The galaxy a verified adapter token speaks for. This, and never the request's own text, says
/// which galaxy is calling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginGalaxy(pub String);

impl FromRequestParts<AppState> for OriginGalaxy {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        let claimed = parts
            .headers
            .get("sg-origin-galaxy")
            .and_then(|value| value.to_str().ok());
        let claims = bearer(&parts.headers)
            .zip(claimed)
            .and_then(|(token, galaxy_id)| {
                app.adapter_tokens
                    .verify(token, galaxy_id, app.clock.now())
                    .ok()
            })
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::UNAUTHORIZED,
                    "invalid_adapter_token",
                    "The adapter token is missing, expired or not for this galaxy and Platform.",
                )
            })?;
        note_speaker(parts, &claims.origin_galaxy_id);
        Ok(Self(claims.origin_galaxy_id))
    }
}

/// The Platform's operator.
pub struct Operator;

impl FromRequestParts<AppState> for Operator {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, ApiError> {
        if is_operator(&parts.headers, app) {
            Ok(Self)
        } else {
            Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "invalid_admin_token",
                "This is for the Platform's operator.",
            ))
        }
    }
}

fn is_operator(headers: &HeaderMap, app: &AppState) -> bool {
    bearer(headers).is_some_and(|token| app.secrets.is_admin_token(token))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

/// The verified galaxy or node behind a request, for the request log.
#[derive(Clone, Debug, Default)]
pub struct Speaker(Arc<OnceLock<String>>);

impl Speaker {
    pub fn id(&self) -> &str {
        self.0.get().map_or("-", String::as_str)
    }
}

/// Puts a galaxy or node into the request log once it has proved who it is.
pub fn note_speaker(parts: &Parts, id: &str) {
    if let Some(speaker) = parts.extensions.get::<Speaker>() {
        let _ = speaker.0.set(id.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_code_is_read_however_it_is_typed() {
        let code = ShortCode("ABCDOIB7".into());
        assert_eq!(code.grouped(), "ABCD-OIB7");
        for typed in [
            "SG-ABCD-OIB7",
            "sg abcd oib7",
            "abcdoib7",
            " ABCD-0187 ",
            "sgabcd0187",
        ] {
            assert_eq!(ShortCode::parse(typed, "SG"), Some(code.clone()), "{typed}");
        }
        // One that happens to begin like the prefix is not cut.
        assert_eq!(
            ShortCode::parse("SGCD-EFGH", "SG"),
            Some(ShortCode("SGCDEFGH".into()))
        );
        for wrong in [
            "",
            "SG",
            "ABCD-EFG",
            "ABCD-EFGH-J",
            "ABCD-EFG!",
            "ÄBCD-EFGH",
        ] {
            assert_eq!(ShortCode::parse(wrong, "SG"), None, "{wrong}");
        }
        let made = ShortCode::generate();
        assert_eq!(ShortCode::parse(&made.grouped(), "SG"), Some(made.clone()));
        assert!(!format!("{made:?}").contains(&made.0));
        assert!(made.hash() != made.hash_for("browser"));
    }
}
