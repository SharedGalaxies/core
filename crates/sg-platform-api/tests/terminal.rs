//! How a player moves through an in-game terminal.

use std::sync::{Arc, Mutex};

use sg_platform_api::client::PlatformClient;
use sg_platform_api::sui::{FIRST_WINDOW_ID, MAX_ROWS};
use sg_platform_api::terminal::{fetch, Loaded, Query, Step, Surface, Terminal};
use sg_platform_api::{
    Access, ClientError, EntryVerdict, ErrorDetail, Galaxy, Listing, ListingDetail, Page,
    PersonRef, Section, SpaceRow, SpaceStatus, Story, Tag,
};
use sg_proto::{SuiButton, SuiKind, SuiOpen, SuiResponse};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const NOW: u64 = 1_800_000_000;
const UNAVAILABLE: &str = "The network directory is not available right now.";

fn tag(id: &str) -> Tag {
    Tag {
        id: id.into(),
        label: id.to_uppercase(),
    }
}

fn galaxies() -> Vec<Galaxy> {
    vec![Galaxy {
        galaxy_id: "lowlight".into(),
        name: "Lowlight".into(),
        color: "#f47fb0".into(),
        open: true,
        link_by_code: false,
        link_by_website: false,
        sign_in: false,
    }]
}

fn listing(name: &str) -> Listing {
    Listing {
        slug: name.into(),
        name: name.into(),
        blurb: format!("All about {name}."),
        tags: Vec::new(),
        posted_by: PersonRef {
            handle: "mirren".into(),
            name: "Mirren".into(),
        },
        detail: ListingDetail::Guild {
            chapters: Vec::new(),
        },
    }
}

fn story(headline: &str) -> Story {
    Story {
        story_id: headline.into(),
        galaxy_id: Some("lowlight".into()),
        section: Section::GalaxyNews,
        headline: headline.into(),
        summary: format!("More on {headline}."),
        link: None,
        published_at_unix: NOW,
        tags: Vec::new(),
        community: None,
        space_id: None,
    }
}

fn space(space_id: &str, status: SpaceStatus) -> SpaceRow {
    SpaceRow {
        space_id: space_id.into(),
        name: format!("The {space_id}"),
        blurb: String::new(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        hosted_by: None,
        access: Access::Public,
        status,
        opened_at_unix: None,
        by_creator: false,
        entry: Some(EntryVerdict::CanEnter),
    }
}

fn open() -> SpaceStatus {
    SpaceStatus::Open {
        visitors: 18,
        max_visitors: 64,
        galaxies: Default::default(),
    }
}

fn scheduled(starts_at_unix: u64) -> SpaceStatus {
    SpaceStatus::Scheduled {
        event_id: "e1".into(),
        starts_at_unix,
        ends_at_unix: starts_at_unix + 3600,
    }
}

fn listings(names: &[&str], next: Option<&str>) -> Loaded {
    Loaded::Listings {
        galaxies: galaxies(),
        page: Page {
            items: names.iter().map(|name| listing(name)).collect(),
            next: next.map(str::to_owned),
        },
    }
}

fn stories(headlines: &[&str], next: Option<&str>) -> Loaded {
    Loaded::Stories {
        galaxies: galaxies(),
        page: Page {
            items: headlines.iter().map(|headline| story(headline)).collect(),
            next: next.map(str::to_owned),
        },
    }
}

/// A player who sees the terminal's last window.
#[derive(Default)]
struct Player {
    terminal: Terminal,
    window: SuiOpen,
}

impl Player {
    /// Opens a surface that loads at once.
    #[track_caller]
    fn at(surface: Surface, loaded: Loaded) -> Self {
        let mut player = Self::default();
        assert!(matches!(player.terminal.open(surface), Step::Fetch(_)));
        player.loads(Ok(loaded));
        player
    }

    #[track_caller]
    fn sees(&mut self, step: Step) -> &SuiOpen {
        let Step::Show(window) = step else {
            panic!("expected a window, got {step:?}");
        };
        assert_ne!(window.sui_id, self.window.sui_id, "ids are used once");
        assert_eq!(self.terminal.window_id(), Some(window.sui_id));
        self.window = window;
        &self.window
    }

    #[track_caller]
    fn loads(&mut self, result: Result<Loaded, ClientError>) -> &SuiOpen {
        let step = self.terminal.loaded(result, NOW);
        self.sees(step)
    }

    fn presses(&mut self, button: SuiButton, row: Option<u32>) -> Step {
        let response = SuiResponse {
            sui_id: self.window.sui_id,
            button: button.into(),
            selected_index: row,
            input_text: String::new(),
        };
        self.terminal.answer(&response, NOW)
    }

    fn picks(&mut self, item: &str) -> Step {
        let mut items = self.window.items.iter();
        let row = items.position(|shown| shown.starts_with(item)).unwrap();
        self.presses(SuiButton::Ok, Some(row as u32))
    }

    fn closes(&mut self) -> Step {
        self.presses(SuiButton::Cancel, None)
    }
}

#[test]
fn a_player_walks_from_the_tabs_to_a_community_and_back() {
    let mut terminal = Terminal::new();
    assert_eq!(
        terminal.open(Surface::Communities),
        Step::Fetch(Query::Tabs)
    );
    assert_eq!(terminal.window_id(), None);
    let tabs = Loaded::Tabs(vec![tag("crafting"), tag("pvp")]);
    let mut player = Player::at(Surface::Communities, tabs);
    assert_eq!(player.window.sui_id, FIRST_WINDOW_ID);
    assert_eq!(player.window.items, ["CRAFTING", "PVP"]);

    let query = Query::Listings {
        tab: tag("pvp"),
        before: None,
    };
    assert_eq!(player.picks("PVP"), Step::Fetch(query));
    let window = player.loads(Ok(listings(&["Aces", "Bandits"], None)));
    assert_eq!(window.title, "Community directory: PVP");

    let details = player.picks("Bandits");
    let window = player.sees(details);
    assert_eq!(window.kind, i32::from(SuiKind::MessageBox));
    assert_eq!(window.title, "Bandits");
    assert!(window.prompt.starts_with("All about Bandits."));

    // Either button of a message leads back, without asking the Platform again.
    let back = player.presses(SuiButton::Ok, None);
    assert_eq!(player.sees(back).title, "Community directory: PVP");
    let back = player.closes();
    assert_eq!(player.sees(back).title, "Community directory");
    assert_eq!(player.closes(), Step::Done);
    assert_eq!(player.terminal.window_id(), None);
    assert_eq!(player.closes(), Step::Done);
}

#[test]
fn a_player_reads_on_through_the_pages_of_the_holonet() {
    let mut player = Player::at(
        Surface::Holonet,
        stories(&["First", "Second"], Some("page-2")),
    );
    assert_eq!(player.window.items.last().unwrap(), "More...");
    let next = Query::Stories {
        before: Some("page-2".into()),
    };
    assert_eq!(player.picks("More..."), Step::Fetch(next));
    let window = player.loads(Ok(stories(&["Third"], None)));
    assert_eq!(window.items, ["Third  [Lowlight]"]);

    let details = player.picks("Third");
    assert!(player.sees(details).prompt.starts_with("More on Third."));
    let back = player.closes();
    assert_eq!(player.sees(back).items, ["Third  [Lowlight]"]);
    let back = player.closes();
    assert!(player.sees(back).items[0].starts_with("First"));
}

#[test]
fn communities_have_pages_too() {
    let mut player = Player::at(Surface::Communities, Loaded::Tabs(vec![tag("pvp")]));
    player.picks("PVP");
    player.loads(Ok(listings(&["Aces"], Some("aces"))));
    let next = Query::Listings {
        tab: tag("pvp"),
        before: Some("aces".into()),
    };
    assert_eq!(player.picks("More..."), Step::Fetch(next));
}

#[test]
fn a_long_list_of_spaces_is_paged_without_asking_again() {
    let rows = |count: usize| (0..count).map(|at| space(&format!("room-{at}"), open()));
    let mut player = Player::at(Surface::Spaces, Loaded::Spaces(rows(45).collect()));
    for (first, shown) in [(20, 21), (40, 5)] {
        let more = player.picks("More...");
        let window = player.sees(more);
        assert_eq!(window.items.len(), shown);
        assert_eq!(window.items[0], format!("The room-{first}  [18 here]"));
    }
    let space_id = "room-42".to_owned();
    assert_eq!(player.picks("The room-42"), Step::Enter { space_id });
    let back = player.closes();
    assert_eq!(player.sees(back).items.len(), MAX_ROWS + 1);
}

#[test]
fn an_open_space_is_entered_and_a_scheduled_one_explained() {
    let unsupported = SpaceRow {
        entry: Some(EntryVerdict::NotApproved),
        ..space("den", open())
    };
    let rows = vec![
        unsupported,
        space("cantina", open()),
        space("market", scheduled(NOW + 3600)),
        space("stage", scheduled(NOW)),
        space("ruin", SpaceStatus::Offline),
    ];
    let mut player = Player::at(Surface::Spaces, Loaded::Spaces(rows));
    // A row is counted among those that are shown.
    let space_id = "cantina".to_owned();
    assert_eq!(player.picks("The cantina"), Step::Enter { space_id });
    assert_eq!(player.terminal.space_name("cantina"), Some("The cantina"));
    assert_eq!(player.terminal.space_name("den"), None);

    let details = player.picks("The market");
    let window = player.sees(details);
    assert_eq!(window.title, "The market");
    assert!(window.prompt.contains("It opens in 1h."));
    let back = player.closes();
    player.sees(back);

    // It began while the list was open.
    let space_id = "stage".to_owned();
    assert_eq!(player.picks("The stage"), Step::Enter { space_id });
    let details = player.picks("The ruin");
    assert!(player.sees(details).prompt.contains("no date is set"));
}

#[test]
fn a_refused_entry_is_explained_and_leads_back_to_the_list() {
    let rows = vec![space("cantina", open())];
    let mut player = Player::at(Surface::Spaces, Loaded::Spaces(rows));
    player.picks("The cantina");
    let full = ClientError::Refused {
        status: 409,
        error: ErrorDetail {
            code: "space_full".into(),
            message: String::new(),
            details: None,
        },
    };
    let told = player.terminal.refused(&full, NOW);
    let window = player.sees(told);
    assert_eq!(window.title, "Shared Spaces terminal");
    assert!(window.prompt.contains("full"));
    let back = player.closes();
    assert_eq!(player.sees(back).items, ["The cantina  [18 here]"]);

    let told = player.terminal.explain("Somewhere\nelse.");
    assert_eq!(player.sees(told).prompt, "Somewhere else.");
}

#[test]
fn an_answer_that_fits_no_row_shows_the_window_again() {
    let mut player = Player::at(Surface::Holonet, stories(&["First"], None));
    for row in [None, Some(1), Some(u32::MAX)] {
        let first = player.window.clone();
        let again = player.presses(SuiButton::Ok, row);
        let window = player.sees(again);
        assert_eq!((&window.title, &window.items), (&first.title, &first.items));
    }
}

#[test]
fn an_answer_to_an_old_window_shows_the_current_one_again() {
    let mut player = Player::at(Surface::Holonet, stories(&["First"], None));
    let old = player.window.sui_id;
    let details = player.picks("First");
    player.sees(details);
    for (sui_id, button) in [(old, SuiButton::Ok), (1, SuiButton::Cancel)] {
        let response = SuiResponse {
            sui_id,
            button: button.into(),
            selected_index: Some(0),
            input_text: String::new(),
        };
        let again = player.terminal.answer(&response, NOW);
        assert_eq!(player.sees(again).title, "First");
    }

    // Opening the terminal again does not bring an old ID back either.
    let last = player.window.sui_id;
    player.terminal.open(Surface::Holonet);
    assert!(player.loads(Ok(stories(&["First"], None))).sui_id > last);
}

#[test]
fn an_answer_while_something_loads_asks_for_it_again() {
    let mut player = Player::at(Surface::Communities, Loaded::Tabs(vec![tag("pvp")]));
    let asked = player.picks("PVP");
    assert_eq!(player.terminal.window_id(), None);
    assert_eq!(player.closes(), asked);
    player.loads(Ok(listings(&["Aces"], None)));
}

#[test]
fn an_unreachable_platform_changes_nothing_else() {
    let mut player = Player::default();
    player.terminal.open(Surface::Spaces);
    let window = player.loads(Err(ClientError::Unreachable));
    assert_eq!(window.kind, i32::from(SuiKind::MessageBox));
    assert_eq!(window.prompt, UNAVAILABLE);
    assert_eq!(player.closes(), Step::Done);

    let mut player = Player::at(Surface::Communities, Loaded::Tabs(vec![tag("pvp")]));
    player.picks("PVP");
    assert_eq!(
        player.loads(Err(ClientError::Unreadable)).prompt,
        UNAVAILABLE
    );
    let back = player.closes();
    assert_eq!(player.sees(back).items, ["PVP"]);

    // An answer to another question is no answer.
    player.picks("PVP");
    assert_eq!(
        player.loads(Ok(stories(&["First"], None))).prompt,
        UNAVAILABLE
    );
}

#[test]
fn a_closed_terminal_forgets_where_the_player_was() {
    let mut player = Player::at(Surface::Holonet, stories(&["First"], None));
    player.terminal.close();
    assert_eq!(player.terminal.window_id(), None);
    assert_eq!(player.picks("First"), Step::Done);
    let late = player.terminal.loaded(Ok(stories(&["Late"], None)), NOW);
    assert_eq!(late, Step::Done);
}

/// Answers `GET`s by path with JSON, and writes down what was asked. Every list has two pages.
async fn stand_in(answers: Vec<(&'static str, String)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let byte = stream.read_u8().await.unwrap();
                request.push(byte);
            }
            let request = String::from_utf8(request).unwrap();
            let target = request.split(' ').nth(1).unwrap().to_owned();
            let path = target.split('?').next().unwrap();
            let answer = answers.iter().find(|(known, _)| *known == path);
            let body = &answer.unwrap().1;
            let next = if target.contains("before=page-2") {
                ""
            } else {
                "sg-next-before: page-2\r\n"
            };
            log.lock().unwrap().push(target);
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 {next}connection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    (url, asked)
}

fn to_json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap()
}

#[tokio::test]
async fn every_query_is_fetched_with_the_contracts_client() {
    let answers = vec![
        ("/api/v1/tags", to_json(&vec![tag("pvp")])),
        ("/api/v1/galaxies", to_json(&galaxies())),
        ("/api/v1/communities", to_json(&vec![listing("Aces")])),
        ("/api/v1/holonet", to_json(&vec![story("First")])),
        (
            "/api/v1/origin/terminal/spaces",
            to_json(&vec![space("cantina", open())]),
        ),
    ];
    let (url, asked) = stand_in(answers).await;
    let client = PlatformClient::new(&url).unwrap();
    let get = async |query: Query| fetch(&client, &query).await.unwrap();

    assert_eq!(get(Query::Tabs).await, Loaded::Tabs(vec![tag("pvp")]));
    let query = Query::Listings {
        tab: tag("pvp"),
        before: Some("aces".into()),
    };
    assert_eq!(get(query).await, listings(&["Aces"], Some("page-2")));
    let query = Query::Stories { before: None };
    assert_eq!(get(query).await, stories(&["First"], Some("page-2")));
    assert_eq!(
        get(Query::Spaces).await,
        Loaded::Spaces(vec![space("cantina", open())])
    );
    let asked = asked.lock().unwrap().clone();
    assert!(asked.contains(&"/api/v1/communities?tag=pvp&limit=20&before=aces".to_owned()));
    assert!(asked.contains(&"/api/v1/holonet?limit=20".to_owned()));
    // The window has no pages of its own, so it is about all of them.
    assert!(asked.contains(&"/api/v1/origin/terminal/spaces".to_owned()));
    assert!(asked.contains(&"/api/v1/origin/terminal/spaces?before=page-2".to_owned()));
}
