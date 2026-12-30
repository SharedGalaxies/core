//! Passkeys: what counts as a proof, and signing in with one.

mod support;

use reqwest::StatusCode;
use serde_json::{json, Value};
use sg_platform::passkey::{register, verify, Invalid, Site};
use sg_platform::store::SqliteStore;
use support::authenticator::{encode, Authenticator, Key};
use support::{refusal, test_key, Browser, TestPlatform};

const ORIGIN: &str = "https://platform.test";
const METHODS: &str = "/api/v1/me/sign-in-methods";

fn site() -> Site {
    Site::of(ORIGIN).unwrap()
}

fn device() -> Authenticator {
    Authenticator::new("platform.test", ORIGIN)
}

fn create(device: &Authenticator, challenge: &str) -> Result<(String, String), Invalid> {
    let answer = serde_json::from_value(device.create("challenge")).unwrap();
    register(&answer, &site(), challenge, &device.user_handle)
}

fn get(device: &mut Authenticator, stored: &str) -> Result<String, Invalid> {
    let answer = serde_json::from_value(device.get("challenge")).unwrap();
    verify(&answer, &site(), "challenge", stored)
}

#[test]
fn a_site_with_passkeys_has_a_domain_name() {
    assert_eq!(site().id, "platform.test");
    let local = Site::of("http://localhost:7800").unwrap();
    assert_eq!(local.id, "localhost");
    assert_eq!(local.origin, "http://localhost:7800");
    assert_eq!(Site::of("http://127.0.0.1:7800"), None);
}

#[test]
fn a_passkey_signs_what_it_is_asked_and_nothing_else_counts() {
    let mut ed = device();
    ed.key = Key::EdDsa(test_key("passkey"));
    for mut device in [device(), ed] {
        let (id, stored) = create(&device, "challenge").unwrap();
        assert_eq!(id, encode(&device.credential_id));
        assert_eq!(get(&mut device, &stored).as_ref(), Ok(&stored));

        // Another challenge, and a signature that is off by one bit.
        let answer = serde_json::from_value(device.get("another")).unwrap();
        assert_eq!(verify(&answer, &site(), "challenge", &stored), Err(Invalid));
        let mut answer = device.get("challenge");
        let signature = answer["signature"].as_str().unwrap();
        let end = if signature.ends_with('A') { "Q" } else { "A" };
        let changed = format!("{}{end}", &signature[..signature.len() - 1]);
        answer["signature"] = json!(changed);
        let answer = serde_json::from_value(answer).unwrap();
        assert_eq!(verify(&answer, &site(), "challenge", &stored), Err(Invalid));

        // A new passkey is not a use of one, nor the other way round.
        let mut mixed = device.get("challenge");
        mixed["client_data"] = json!(device.client_data("webauthn.create", "challenge"));
        let mixed = serde_json::from_value(mixed).unwrap();
        assert_eq!(verify(&mixed, &site(), "challenge", &stored), Err(Invalid));
    }
    // The key of another device.
    let (_, stored) = create(&device(), "challenge").unwrap();
    assert_eq!(get(&mut device(), &stored), Err(Invalid));
    assert_eq!(create(&device(), "another"), Err(Invalid));
}

#[test]
fn a_passkey_of_another_page_or_without_its_user_does_not_count() {
    let spoil: [fn(&mut Authenticator); 7] = [
        |device| device.origin = "https://platform.test.example".into(),
        |device| device.origin = "http://platform.test".into(),
        |device| device.site_id = "test".into(),
        |device| device.flags = 1,
        |device| device.flags = 4,
        |device| device.flags = 0,
        // It says that it was copied and that it cannot be.
        |device| device.flags = 0x15,
    ];
    for spoil in spoil {
        let mut device = device();
        let (_, stored) = create(&device, "challenge").unwrap();
        spoil(&mut device);
        assert_eq!(create(&device, "challenge"), Err(Invalid));
        assert_eq!(get(&mut device, &stored), Err(Invalid));
    }
}

#[test]
fn a_passkey_that_can_be_copied_counts() {
    for flags in [0x0d, 0x1d] {
        let mut device = device();
        device.flags = flags;
        let (_, stored) = create(&device, "challenge").unwrap();
        assert!(get(&mut device, &stored).is_ok(), "{flags:#x}");
    }
}

#[test]
fn a_passkey_says_whose_it_is() {
    let mut device = device();
    let (_, stored) = create(&device, "challenge").unwrap();
    for user_handle in [encode(b"sorrel"), String::new()] {
        device.user_handle = user_handle;
        assert_eq!(get(&mut device, &stored), Err(Invalid));
    }
}

#[test]
fn a_page_inside_another_site_does_not_count() {
    let device = device();
    let data = json!({
        "type": "webauthn.create", "challenge": "challenge", "origin": ORIGIN, "crossOrigin": true,
    });
    let mut answer = device.create("challenge");
    answer["client_data"] = json!(encode(data.to_string().as_bytes()));
    let answer = serde_json::from_value(answer).unwrap();
    assert_eq!(
        register(&answer, &site(), "challenge", &device.user_handle),
        Err(Invalid)
    );
}

#[test]
fn a_counter_never_goes_back() {
    let mut device = device();
    device.count = 7;
    let (_, stored) = create(&device, "challenge").unwrap();
    let stored = get(&mut device, &stored).unwrap();
    device.count = 7; // so the next use says 8 again
    assert_eq!(get(&mut device, &stored), Err(Invalid));
    assert!(get(&mut device, &stored).is_ok());
    device.count = 0;
    assert_eq!(get(&mut device, &stored), Err(Invalid));
}

#[test]
fn nonsense_is_refused_wherever_it_is_cut() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let answer = device().create("challenge");
    let whole = URL_SAFE_NO_PAD
        .decode(answer["authenticator_data"].as_str().unwrap())
        .unwrap();
    let try_with = |data: &[u8]| {
        let mut answer = answer.clone();
        answer["authenticator_data"] = json!(encode(data));
        let answer = serde_json::from_value(answer).unwrap();
        register(&answer, &site(), "challenge", "bWlycmVu")
    };
    assert!(try_with(&whole).is_ok());
    for length in 0..whole.len() {
        assert_eq!(try_with(&whole[..length]), Err(Invalid), "{length}");
    }
    // Every byte of the key's structure matters.
    let key = whole.len() - 77;
    for at in key..key + 10 {
        let mut changed = whole.clone();
        changed[at] ^= 0x40;
        assert_eq!(try_with(&changed), Err(Invalid), "{at}");
    }
}

/// Made with OpenSSL.
#[test]
fn an_rsa_passkey_counts() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let modulus = URL_SAFE_NO_PAD.decode(RSA_MODULUS).unwrap();
    let ec = device().create("challenge");
    let ec = ec["authenticator_data"].as_str().unwrap();
    let ec = URL_SAFE_NO_PAD.decode(ec).unwrap();
    let mut data = ec[..ec.len() - 77].to_vec();
    data.extend([0xa4, 1, 3, 3, 0x39, 1, 0, 0x20, 0x59, 1, 0]);
    data.extend(&modulus);
    data.extend([0x21, 0x43, 1, 0, 1]);
    let new = json!({
        "client_data": device().client_data("webauthn.create", "challenge"),
        "authenticator_data": encode(&data),
    });
    let new = serde_json::from_value(new).unwrap();
    let (id, stored) = register(&new, &site(), "challenge", "bWlycmVu").unwrap();
    let use_of = |signature: &str| {
        let answer = json!({
            "credential_id": id, "client_data": RSA_CLIENT_DATA, "signature": signature,
            "user_handle": "bWlycmVu",
            "authenticator_data": encode(&ec[..37].iter().enumerate()
                .map(|(at, byte)| if at == 32 { 5 } else { *byte }).collect::<Vec<_>>()),
        });
        let answer = serde_json::from_value(answer).unwrap();
        verify(&answer, &site(), "rsa-challenge", &stored)
    };
    assert_eq!(use_of(RSA_SIGNATURE).as_ref(), Ok(&stored));
    assert_eq!(use_of(&RSA_SIGNATURE.replace('A', "B")), Err(Invalid));
}

const RSA_MODULUS: &str = "wfiZ5Ae65CtupXKqWaozOq9hqGGwrCaM8_RWnOA2WMds8DVrgFSE5SsdTz9oWmx1LLzU_35wjDfjztH3pm5D1k8RuXWhppOfjnubaPIwzhP343BznNbKPdijzSvWvWXzywqCp-vxNeFWIbniTQKZmormjIC4Sd_XpCb8WM0J2qgaN2mXg3M-CDXebR9V1KEklnSKtcJKm8hv9GvPVw5xuXeFQLohsTjAJF0sqp_l9WcqT1YNxi5JZOGPhqPmIV2QsRyS1nakcxo8_iDNsmqEXn5fLTtpFsnETfw-ztudJkQzMdP3ltWglJKKRx-CRWBRUW0dr8KKuvGpAjEJ4Ft12w";
const RSA_CLIENT_DATA: &str = "eyJ0eXBlIjogIndlYmF1dGhuLmdldCIsICJjaGFsbGVuZ2UiOiAicnNhLWNoYWxsZW5nZSIsICJvcmlnaW4iOiAiaHR0cHM6Ly9wbGF0Zm9ybS50ZXN0In0";
const RSA_SIGNATURE: &str = "OlVlY6WUgqJBWNkoGvhGEsJIPMnbN_TRzHPTHWjrigBZPpCnvfD7SQSQkXgs0_gDX6KjXLnIYLH0kQTkA3TbRUwHeSoQPMf5jb4ohe7CUnK2rJdWXdPJzwkI5e4WVoK7mNUtiKvTyFhQ6yLdKhw4yJy0bauHZ3hoA5HqZB1Ni3CH-gStyTGMBGdy9Qgu6kFH_4pyQxLkSqBiK3K4BTDrOIvP33PGb09n49ZniK5szq_qCzNU-B9XI0DUgXIn64LBeeiTT_6OBe2qWFtLBU1zY89ZkVMtpC37HiTLOj_aXEqfsecJRhl-bRFwMcXMO5BOQHP1MP4YDIAxSiiXH17DjQ";

// ------------------------------------------------------------ Over the API

/// A Platform with a name, since an address has no passkeys.
async fn platform() -> TestPlatform {
    let configure = |config: &mut sg_platform::config::Config| {
        config.public_url = config.public_url.replace("127.0.0.1", "localhost");
    };
    TestPlatform::start_with(SqliteStore::in_memory().unwrap(), configure, |_| {}).await
}

async fn start(browser: &mut Browser, path: &str, method: &str) -> Value {
    let started = browser.post(path, json!({ "method": method })).await;
    started.ok().json()
}

/// Answers for a new passkey and returns what comes of it.
async fn make(browser: &mut Browser, path: &str, device: &mut Authenticator) -> support::Answer {
    let started = start(browser, path, "new_passkey").await;
    assert_eq!(started["site_id"], "localhost");
    device.user_handle = started["user_id"].as_str().unwrap().to_owned();
    let mut answer = device.create(started["challenge"].as_str().unwrap());
    answer["method"] = json!("new_passkey");
    browser.post("/api/v1/sign-in/finish", answer).await
}

async fn enter(browser: &mut Browser, device: &mut Authenticator) -> support::Answer {
    let started = start(browser, "/api/v1/sign-in", "passkey").await;
    assert_eq!(started["known"], json!([]), "nobody is named");
    let mut answer = device.get(started["challenge"].as_str().unwrap());
    answer["method"] = json!("passkey");
    browser.post("/api/v1/sign-in/finish", answer).await
}

#[tokio::test]
async fn a_passkey_makes_an_account_and_signs_in_to_it() {
    let platform = platform().await;
    let mut device = Authenticator::new("localhost", &platform.public_url);
    let mut browser = platform.browser();
    let made = make(&mut browser, "/api/v1/sign-in", &mut device)
        .await
        .ok();
    assert_eq!(made.json::<Value>()["outcome"], "choose_handle");
    let held: Value = browser.get("/api/v1/sign-in/held").await.ok().json();
    assert_eq!(held["provider"], "Passkey");
    browser.choose_handle("mirren").await.ok();

    let mut elsewhere = platform.browser();
    let answer = enter(&mut elsewhere, &mut device).await.ok();
    assert_eq!(answer.json::<Value>()["outcome"], "signed_in");
    let who = elsewhere.passport().await.as_others_see_it.handle;
    assert_eq!(who, "mirren");

    // Nobody signs in by saying that a passkey which exists is new, or with one that is unknown.
    let again = make(&mut platform.browser(), "/api/v1/sign-in", &mut device).await;
    assert_eq!(again.json::<Value>()["outcome"], "choose_handle");
    let mut stranger = Authenticator::new("localhost", &platform.public_url);
    let answer = enter(&mut platform.browser(), &mut stranger).await;
    assert_eq!(answer.error(), refusal(401, "unknown_passkey"));
}

#[tokio::test]
async fn a_challenge_is_good_once_in_one_browser_for_one_purpose() {
    let platform = platform().await;
    let mut device = Authenticator::new("localhost", &platform.public_url);
    let mut browser = platform.browser();
    make(&mut browser, "/api/v1/sign-in", &mut device)
        .await
        .ok();
    browser.choose_handle("mirren").await.ok();

    let finish = "/api/v1/sign-in/finish";
    let late = refusal(400, "sign_in_expired");
    let mut victim = platform.browser();
    let started = start(&mut victim, "/api/v1/sign-in", "passkey").await;
    let challenge = started["challenge"].as_str().unwrap();
    let mut answer = device.get(challenge);
    answer["method"] = json!("passkey");
    let mut other = platform.browser();
    assert_eq!(other.post(finish, answer.clone()).await.error(), late);
    start(&mut other, "/api/v1/sign-in", "passkey").await;
    assert_eq!(other.post(finish, answer.clone()).await.error(), late);
    let cookies = victim.cookies.clone();
    victim.post(finish, answer.clone()).await.ok();
    let mut again = platform.browser();
    again.cookies = cookies;
    assert_eq!(again.post(finish, answer).await.error(), late);

    let started = start(&mut other, "/api/v1/sign-in", "new_passkey").await;
    let mut answer = device.get(started["challenge"].as_str().unwrap());
    answer["method"] = json!("passkey");
    assert_eq!(other.post(finish, answer).await.error(), late);
}

#[tokio::test]
async fn a_passkey_is_attached_once_and_to_nobody_else() {
    let platform = platform().await;
    let mut device = Authenticator::new("localhost", &platform.public_url);
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    make(&mut mirren, METHODS, &mut device).await.ok();
    let started = start(&mut mirren, METHODS, "new_passkey").await;
    assert_eq!(started["known"], json!([encode(&device.credential_id)]));

    // Somebody else's device claims the same ID, on the same account and on another.
    let mut forged = Authenticator::new("localhost", &platform.public_url);
    forged.credential_id = device.credential_id.clone();
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;
    for browser in [&mut sorrel, &mut mirren] {
        let answer = make(browser, METHODS, &mut forged).await;
        assert_eq!(answer.error(), refusal(409, "method_in_use"));
    }
    let answer = enter(&mut platform.browser(), &mut forged).await;
    assert_eq!(answer.error(), refusal(400, "invalid_answer"));
}

#[tokio::test]
async fn a_platform_without_a_domain_name_offers_no_passkeys() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    let offered: Value = browser.get("/api/v1/sign-in").await.ok().json();
    assert_eq!(offered["passkeys"], false);
    let start = json!({ "method": "passkey" });
    let answer = browser.post("/api/v1/sign-in", start).await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert_eq!(answer.error(), refusal(409, "method_unavailable"));
}
