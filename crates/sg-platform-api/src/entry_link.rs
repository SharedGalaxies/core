//! Links that lead into one Shared Space.

use reqwest::Url;

/// What launchers and the character select screen register themselves for.
pub const LAUNCH_SCHEME: &str = "sharedgalaxies";
const PAGE: &str = "/enter";

/// Which Shared Space someone was sent to, and on which Platform. It lets nobody in: the player's
/// Origin Galaxy still asks for a visit token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryLink {
    /// The Platform's public URL, such as `https://platform.example.org`.
    pub platform: String,
    pub space_id: String,
}

impl EntryLink {
    /// A page of the Platform about how to enter, for sending to others.
    pub fn web_url(&self) -> String {
        let query = form(&[("space", &self.space_id)]);
        format!("{}{PAGE}?{query}", self.platform)
    }

    /// The same for a launcher or the character select screen.
    pub fn launch_uri(&self) -> String {
        let query = form(&[("platform", &self.platform), ("space", &self.space_id)]);
        format!("{LAUNCH_SCHEME}://enter?{query}")
    }

    /// Reads either kind of link. Whoever acts on it checks that `platform` is the one that its galaxy
    /// is on.
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text.trim()).ok()?;
        let field = |name: &str| {
            let mut fields = url.query_pairs();
            let (_, value) = fields.find(|(key, _)| key == name)?;
            (!value.is_empty()).then(|| value.into_owned())
        };
        let platform = if url.scheme() == LAUNCH_SCHEME {
            (url.host_str() == Some("enter")).then_some(())?;
            let platform = Url::parse(&field("platform")?).ok()?;
            matches!(platform.scheme(), "https" | "http").then_some(platform)?
        } else {
            let is_page = matches!(url.scheme(), "https" | "http") && url.path() == PAGE;
            is_page.then(|| url.clone())?
        };
        Some(Self {
            platform: platform.origin().ascii_serialization(),
            space_id: field("space")?,
        })
    }
}

fn form(fields: &[(&str, &str)]) -> String {
    let mut url = Url::parse("x://x").expect("a URL");
    url.query_pairs_mut().extend_pairs(fields);
    url.query().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_links_lead_to_the_same_space() {
        let link = EntryLink {
            platform: "https://platform.example.org".into(),
            space_id: "a&b=c d".into(),
        };
        assert_eq!(EntryLink::parse(&link.web_url()), Some(link.clone()));
        assert_eq!(EntryLink::parse(&link.launch_uri()), Some(link));
    }

    #[test]
    fn other_links_lead_nowhere() {
        for text in [
            "",
            "https://platform.example.org/spaces?space=cantina",
            "https://platform.example.org/enter",
            "https://platform.example.org/enter?space=",
            "sharedgalaxies://enter?space=cantina",
            "sharedgalaxies://leave?platform=https%3A%2F%2Fa.example&space=cantina",
            "sharedgalaxies://enter?platform=file%3A%2F%2F%2Fetc&space=cantina",
            "javascript:alert(1)",
        ] {
            assert_eq!(EntryLink::parse(text), None, "{text}");
        }
    }
}
