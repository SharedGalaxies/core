use std::collections::HashMap;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::SigningKey;
use reqwest::header::LOCATION;
use reqwest::{redirect, Client, StatusCode, Url};
use serde_json::Value;
use sg_mock_origin::{MockGalaxy, MockOrigin, AUTHORIZE_PATH, CHARACTERS_PATH, SCOPE, TOKEN_PATH};
use sg_platform_api::{signed, ConsentedCharacters, HistoryAttestation};
use sha2::{Digest, Sha256};

const REDIRECT: &str = "https://platform.example.org/link/lowlight/callback";
const VERIFIER: &str = "a-verifier-of-at-least-forty-three-characters";

fn key() -> SigningKey {
    SigningKey::from_bytes(&[5; 32])
}

async fn galaxy() -> MockOrigin {
    let mut galaxy = MockGalaxy::new("lowlight", "Lowlight", key());
    galaxy.redirect_uris.push(REDIRECT.into());
    let mut mirren = galaxy.character("501", "Mirren Vos", "Master Musician");
    mirren
        .history
        .push(galaxy.attest(&mirren, "r-1", "Master Musician", "2025"));
    let other = galaxy.character("502", "Dax", "");
    let stranger = galaxy.character("900", "Stranger", "");
    let galaxy = galaxy
        .with_player("station-mirren", vec![mirren, other])
        .with_player("station-other", vec![stranger]);
    MockOrigin::start(galaxy).await.unwrap()
}

fn client() -> Client {
    Client::builder()
        .redirect(redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap()
}

fn authorize_params() -> HashMap<&'static str, String> {
    HashMap::from([
        ("response_type", "code".to_owned()),
        ("client_id", "shared-galaxies".to_owned()),
        ("redirect_uri", REDIRECT.to_owned()),
        ("scope", SCOPE.to_owned()),
        ("state", "s&1".to_owned()),
        (
            "code_challenge",
            URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER)),
        ),
        ("code_challenge_method", "S256".to_owned()),
    ])
}

/// Query of the address the browser is sent back to.
fn sent_back(response: &reqwest::Response) -> HashMap<String, String> {
    let location = response.headers()[LOCATION].to_str().unwrap();
    assert!(location.starts_with(REDIRECT), "{location}");
    Url::parse(location)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

async fn decide(
    origin: &MockOrigin,
    decision: &str,
    characters: &[&str],
) -> HashMap<String, String> {
    let url = origin.endpoint(AUTHORIZE_PATH);
    let page = client()
        .get(&url)
        .query(&authorize_params())
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let page = page.text().await.unwrap();
    let request = page.split_once("name=\"request\" value=\"").unwrap().1;
    let request = request.split_once('"').unwrap().0;
    let mut form = vec![
        ("request", request),
        ("player", "station-mirren"),
        ("decision", decision),
    ];
    form.extend(characters.iter().map(|id| ("character", *id)));
    let response = client().post(&url).form(&form).send().await.unwrap();
    // The page's request ID works once.
    let again = client().post(&url).form(&form).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::BAD_REQUEST);
    sent_back(&response)
}

async fn swap(origin: &MockOrigin, code: &str, change: (&str, &str)) -> (StatusCode, Value) {
    let mut form = HashMap::from([
        ("grant_type", "authorization_code"),
        ("client_id", "shared-galaxies"),
        ("redirect_uri", REDIRECT),
        ("code", code),
        ("code_verifier", VERIFIER),
    ]);
    form.insert(change.0, change.1);
    let url = origin.endpoint(TOKEN_PATH);
    let response = client().post(url).form(&form).send().await.unwrap();
    (response.status(), response.json().await.unwrap())
}

async fn characters(origin: &MockOrigin, token: &str) -> reqwest::Response {
    let url = origin.endpoint(CHARACTERS_PATH);
    client().get(url).bearer_auth(token).send().await.unwrap()
}

#[tokio::test]
async fn consent_leads_to_the_ticked_characters_and_no_others() {
    let origin = galaxy().await;
    // `900` is another player's.
    let answer = decide(&origin, "allow", &["501", "900"]).await;
    assert_eq!(answer["state"], "s&1");
    let (status, token) = swap(&origin, &answer["code"], ("", "")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(token["token_type"], "Bearer");
    let token = token["access_token"].as_str().unwrap();
    let response = characters(&origin, token).await;
    let text = response.text().await.unwrap();
    assert!(!text.contains("station-mirren"), "{text}");
    let shared: ConsentedCharacters = serde_json::from_str(&text).unwrap();
    assert_eq!(shared.characters.len(), 1);
    let shell = &shared.characters[0].shell;
    assert_eq!(shell.canonical_character_id, "501");
    assert_eq!(shell.origin_galaxy_id, "lowlight");
    let history = &shared.characters[0].history[0];
    let opened = signed::open::<HistoryAttestation>(history, &[key().verifying_key()]).unwrap();
    assert_eq!(opened.record.title, "Master Musician");
}

#[tokio::test]
async fn a_denial_brings_no_code() {
    let origin = galaxy().await;
    let answer = decide(&origin, "deny", &["501"]).await;
    assert_eq!(answer["error"], "access_denied");
    assert!(!answer.contains_key("code"));
}

#[tokio::test]
async fn a_code_works_once_for_whoever_asked_for_it() {
    let origin = galaxy().await;
    for change in [
        (
            "code_verifier",
            "another-verifier-of-at-least-forty-three-characters",
        ),
        ("code_verifier", ""),
        (
            "redirect_uri",
            "https://platform.example.org/link/lowlight/callback/",
        ),
        ("code", "made-up"),
    ] {
        let answer = decide(&origin, "allow", &["501"]).await;
        let (status, body) = swap(&origin, &answer["code"], change).await;
        assert_eq!(
            (status, &body["error"]),
            (StatusCode::BAD_REQUEST, &"invalid_grant".into())
        );
    }

    let code = &decide(&origin, "allow", &["501"]).await["code"];
    let (_, first) = swap(&origin, code, ("", "")).await;
    let token = first["access_token"].as_str().unwrap();
    assert_eq!(characters(&origin, token).await.status(), StatusCode::OK);
    let (status, _) = swap(&origin, code, ("", "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // The second use shows that the code has leaked, which ends the first one's token.
    assert_eq!(
        characters(&origin, token).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_old_code_is_refused() {
    let origin = galaxy().await;
    origin.update(|galaxy| galaxy.code_lifetime = Duration::ZERO);
    let answer = decide(&origin, "allow", &["501"]).await;
    let (status, _) = swap(&origin, &answer["code"], ("", "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_browser_is_never_sent_to_an_address_the_galaxy_does_not_know() {
    let origin = galaxy().await;
    for (name, value) in [
        (
            "redirect_uri",
            "https://evil.example/link/lowlight/callback",
        ),
        ("client_id", "someone-else"),
    ] {
        let mut params = authorize_params();
        params.insert(name, value.to_owned());
        let url = origin.endpoint(AUTHORIZE_PATH);
        let response = client().get(url).query(&params).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!response.headers().contains_key(LOCATION));
    }
}

#[tokio::test]
async fn a_request_without_pkce_is_refused() {
    let origin = galaxy().await;
    for (name, value) in [("code_challenge_method", "plain"), ("code_challenge", "")] {
        let mut params = authorize_params();
        params.insert(name, value.to_owned());
        let url = origin.endpoint(AUTHORIZE_PATH);
        let response = client().get(url).query(&params).send().await.unwrap();
        assert_eq!(sent_back(&response)["error"], "invalid_request");
    }
}

#[tokio::test]
async fn it_serves_loopback_only_and_stops() {
    let everywhere = "0.0.0.0:0".parse().unwrap();
    let galaxy_config = MockGalaxy::new("lowlight", "Lowlight", key());
    assert!(MockOrigin::start_on(everywhere, galaxy_config)
        .await
        .is_err());

    let origin = galaxy().await;
    let url = origin.endpoint(CHARACTERS_PATH);
    let client = client();
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    origin.stop().await;
    assert!(client.get(&url).send().await.is_err());
}

#[tokio::test]
async fn recorded_requests_redact_secrets_and_are_bounded() {
    use reqwest::header::{AUTHORIZATION, COOKIE};
    use sg_mock_origin::MAX_RECORDED_REQUESTS;

    let origin = galaxy().await;
    let auth_url = origin.endpoint(AUTHORIZE_PATH);
    let mut params = authorize_params();
    params.insert("state", "SUPER_SECRET_STATE".into());

    // Send a Cookie header and secret query parameters to authorize.
    let res = client()
        .get(&auth_url)
        .header(COOKIE, "sg_session=PLATFORM_COOKIE_SECRET")
        .query(&params)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let html = res.text().await.unwrap();
    let req_id = html
        .split_once("name=\"request\" value=\"")
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0
        .to_owned();

    // Consent POST and token exchange carry request ID, player account, code, and verifier.
    let decided = client()
        .post(&auth_url)
        .header(COOKIE, "sg_session=PLATFORM_COOKIE_SECRET")
        .form(&[
            ("request", req_id.as_str()),
            ("player", "station-mirren"),
            ("decision", "allow"),
            ("character", "501"),
        ])
        .send()
        .await
        .unwrap();
    let code = sent_back(&decided)["code"].clone();
    let (status, token_json) = swap(&origin, &code, ("", "")).await;
    assert_eq!(status, StatusCode::OK);
    let access_token = token_json["access_token"].as_str().unwrap().to_owned();
    let chars = characters(&origin, &access_token).await;
    assert_eq!(chars.status(), StatusCode::OK);

    let recorded = origin.requests();
    assert_eq!(recorded.len(), 4);
    for secret in [
        "PLATFORM_COOKIE_SECRET",
        "SUPER_SECRET_STATE",
        &req_id,
        "station-mirren",
        &code,
        VERIFIER,
        &access_token,
    ] {
        for req in &recorded {
            assert!(!req.uri.contains(secret), "uri leaked {secret}");
            assert!(!req.body.contains(secret), "body leaked {secret}");
            for value in req.headers.values() {
                assert!(
                    !value.to_str().unwrap_or("").contains(secret),
                    "header leaked {secret}"
                );
            }
            let debug = format!("{req:?}");
            assert!(!debug.contains(secret), "Debug leaked {secret}");
        }
    }
    assert_eq!(recorded[0].headers[COOKIE], "[redacted]");
    assert_eq!(recorded[3].headers[AUTHORIZATION], "Bearer [redacted]");
    assert!(
        !recorded[1].body.contains("501"),
        "consent body leaked canonical character ID: {}",
        recorded[1].body
    );
    assert!(
        recorded[1].body.contains("character=[redacted]"),
        "expected redacted character parameter: {}",
        recorded[1].body
    );
    // Debug must also omit non-secret header values and bodies.
    let debug_0 = format!("{:?}", recorded[0]);
    assert!(!debug_0.contains("shared-galaxies"), "{debug_0}");

    // Non-secret verification helpers track cryptographic PKCE and bearer checks.
    let exchanges = origin.verified_pkce_exchanges();
    assert_eq!(exchanges.len(), 1);
    assert_eq!(
        exchanges[0].code_challenge,
        URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER))
    );
    assert_eq!(exchanges[0].verifier_len, VERIFIER.len());
    let bearer_auths = origin.verified_bearer_auths();
    assert_eq!(bearer_auths.len(), 1);
    assert_eq!(
        bearer_auths[0].access_token_sha256,
        exchanges[0].access_token_sha256
    );
    assert_eq!(
        origin.find_verified_secret(&format!("code_verifier={VERIFIER}")),
        Some("code_verifier")
    );
    assert_eq!(
        origin.find_verified_secret(&format!("Authorization: Bearer {access_token}")),
        Some("access_token")
    );
    assert_eq!(
        origin.find_verified_secret("Authorization: Bearer [redacted] code_verifier=[redacted]"),
        None
    );

    // Bound check: sending more than MAX_RECORDED_REQUESTS keeps only the newest entries.
    let url = origin.endpoint(CHARACTERS_PATH);
    let http = client();
    for _ in 0..(MAX_RECORDED_REQUESTS + 20) {
        let _ = http.get(&url).send().await.unwrap();
    }
    assert_eq!(origin.requests().len(), MAX_RECORDED_REQUESTS);
}

#[tokio::test]
async fn recorded_requests_redact_referer_character_ids_and_percent_encoded_param_names() {
    use reqwest::header::{CONTENT_TYPE, REFERER};

    let origin = galaxy().await;
    let auth_url = origin.endpoint(AUTHORIZE_PATH);
    let token_url = origin.endpoint(TOKEN_PATH);

    // Query with Referer carrying OAuth code/state and percent-encoded sensitive param names.
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
    let encoded_redirect = "https%3A%2F%2Fplatform.example.org%2Flink%2Flowlight%2Fcallback";
    let raw_query = format!(
        "response_type=code&client_id=shared-galaxies&redirect_uri={encoded_redirect}&scope=shells%3Aread\
         &%73tate=PCT_STATE_SECRET&code%5fchallenge={challenge}&code_challenge_method=S256\
         &character%5Fid=CHAR_ID_QUERY_SECRET"
    );
    let res = client()
        .get(format!("{auth_url}?{raw_query}"))
        .header(
            REFERER,
            "https://platform.example.org/link/lowlight/callback?code=REFERER_CODE_SECRET&state=REFERER_STATE_SECRET",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let html = res.text().await.unwrap();
    let req_id = html
        .split_once("name=\"request\" value=\"")
        .unwrap()
        .1
        .split_once('"')
        .unwrap()
        .0
        .to_owned();

    // Consent POST with percent-encoded `%63haracter` and `character_id` names.
    let consent_body = format!(
        "request={req_id}&player=station-mirren&decision=allow&%63haracter=501&character_id=CHAR_ID_BODY_SECRET"
    );
    let decided = client()
        .post(&auth_url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(
            REFERER,
            "https://platform.example.org/oauth/authorize?state=REFERER_POST_SECRET",
        )
        .body(consent_body)
        .send()
        .await
        .unwrap();
    let answer = sent_back(&decided);
    assert_eq!(answer["state"], "PCT_STATE_SECRET");
    let code = answer["code"].clone();

    // Token POST with percent-encoded `code%5fverifier` and `%63ode` parameter names.
    let token_body = format!(
        "grant_type=authorization_code&client_id=shared-galaxies&redirect_uri={encoded_redirect}\
         &%63ode={code}&code%5fverifier={VERIFIER}"
    );
    let token_res = client()
        .post(&token_url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(token_body)
        .send()
        .await
        .unwrap();
    assert_eq!(token_res.status(), StatusCode::OK);

    let recorded = origin.requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].headers[REFERER], "[redacted]");
    assert_eq!(recorded[1].headers[REFERER], "[redacted]");
    assert!(
        recorded[1].body.contains("%63haracter=[redacted]"),
        "{}",
        recorded[1].body
    );
    assert!(
        recorded[1].body.contains("character_id=[redacted]"),
        "{}",
        recorded[1].body
    );
    assert!(
        !recorded[1].body.contains("501"),
        "percent-encoded character param leaked ID: {}",
        recorded[1].body
    );
    assert!(
        recorded[2].body.contains("code%5fverifier=[redacted]"),
        "{}",
        recorded[2].body
    );
    assert!(
        recorded[2].body.contains("%63ode=[redacted]"),
        "{}",
        recorded[2].body
    );

    for secret in [
        "REFERER_CODE_SECRET",
        "REFERER_STATE_SECRET",
        "REFERER_POST_SECRET",
        "PCT_STATE_SECRET",
        "CHAR_ID_QUERY_SECRET",
        "CHAR_ID_BODY_SECRET",
        &req_id,
        &code,
        VERIFIER,
        &challenge,
    ] {
        for req in &recorded {
            assert!(
                !req.uri.contains(secret),
                "uri leaked {secret}: {}",
                req.uri
            );
            assert!(
                !req.body.contains(secret),
                "body leaked {secret}: {}",
                req.body
            );
            for value in req.headers.values() {
                assert!(
                    !value.to_str().unwrap_or("").contains(secret),
                    "header leaked {secret}"
                );
            }
        }
    }
}
