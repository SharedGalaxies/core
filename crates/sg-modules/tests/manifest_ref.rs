//! References to signed stream manifests.

use sg_modules::{ManifestRefError, SignedManifestRef};

#[test]
fn a_stream_manifest_needs_a_valid_https_url() {
    for url in [
        "https://assets.example",
        "https://assets.example:8443/armor.json?v=1#top",
        "https://127.0.0.1/armor.json",
        "https://[::1]:8443/armor.json",
        "https://cdn-1.xn--bcher-kva.example/armor.json",
        "https://3com.example/armor.json",
        "https://localhost:65535/armor.json",
    ] {
        let manifest = SignedManifestRef::new(url, "sig").expect(url);
        assert_eq!((manifest.url(), manifest.signature()), (url, "sig"));
    }
    for url in [
        "",
        " ",
        "assets.example/armor.json",
        "http://assets.example/armor.json",
        "https://",
        "https:///armor.json",
        "https://?armor",
        "https://:443/armor.json",
        "https://assets..example/armor.json",
        "https://user@assets.example/armor.json",
        "https://assets.example:port/armor.json",
        "https://assets.example:+443/armor.json",
        "https://assets.example:/armor.json",
        "https://assets.example:99999/armor.json",
        "https://[::1/armor.json",
        "https://[nope]/armor.json",
        "https://[127.0.0.1]/armor.json",
        "https://[::1]8443/armor.json",
        "https://[1:2:3:4:5:6:7:8:9]/armor.json",
        "https://::1/armor.json",
        "https://999.999.999.999/manifest.json",
        "https://256.0.0.1/armor.json",
        "https://127.1/armor.json",
        "https://1.2.3.4.5/armor.json",
        "https://127.0.0.01/armor.json",
        "https://2130706433/armor.json",
        "https://0x7f000001/armor.json",
        "https://0x7f.0.0.0x1/armor.json",
        "https://assets.example:0/armor.json",
        "https://assets.example:443:443/armor.json",
        "https://.assets.example/armor.json",
        "https://-assets.example/armor.json",
        "https://assets-.example/armor.json",
        "https://my_assets.example/armor.json",
        "https://b\u{fc}cher.example/armor.json",
        "https://assets.example\\@evil.example/armor.json",
        "https://assets.example/my armor.json",
        "https://assets.example/armor.json\n",
    ] {
        assert_eq!(
            SignedManifestRef::new(url, "sig"),
            Err(ManifestRefError::InvalidUrl),
            "{url:?}"
        );
    }
    let label = "a".repeat(63);
    for (host, valid) in [
        (format!("{label}.example"), true),
        (format!("{label}a.example"), false),
        ([&*label; 4].join("."), false),
    ] {
        let manifest = SignedManifestRef::new(format!("https://{host}/armor.json"), "sig");
        assert_eq!(manifest.is_ok(), valid, "{host}");
    }
}

#[test]
fn a_stream_manifest_needs_a_signature() {
    for signature in ["", "  ", "two parts"] {
        assert_eq!(
            SignedManifestRef::new("https://assets.example/armor.json", signature),
            Err(ManifestRefError::InvalidSignature),
            "{signature:?}"
        );
    }
}
