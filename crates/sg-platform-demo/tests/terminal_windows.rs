//! What a Platform shows at a terminal, as pages of the Restoration client.

use sg_adapter_restoration::sui_page::{open_page, OpenPage};
use sg_platform::fixtures::Fixtures;
use sg_platform_api::sui::{self, FIRST_WINDOW_ID};
use sg_platform_api::{ClientError, DirectoryReader, SpaceDirectory, Tag};
use sg_proto::SuiKind;

#[test]
fn every_terminal_window_is_a_page_the_client_knows() {
    let now = 1_800_000_000;
    let network = Fixtures::new(now);
    let galaxies = network.galaxies();
    let tab = Tag {
        id: "pvp".into(),
        label: "PvP".into(),
    };
    let listings = network.listings(None, 20).unwrap();
    let stories = network.stories(20, now).unwrap();
    let spaces = network.rows(Some("lowlight"), now).unwrap();
    assert!(!listings.is_empty() && !stories.is_empty() && !spaces.is_empty());

    let mut windows = vec![
        sui::community_tabs(std::slice::from_ref(&tab)).open,
        sui::communities(&tab, &galaxies, &listings, true).open,
        sui::communities(&tab, &galaxies, &[], false).open,
        sui::holonet(&galaxies, &stories, true).open,
        sui::spaces(&spaces, now, true).open,
        sui::message(
            "Shared Spaces terminal",
            "That room is behind another terminal.",
        ),
        sui::refusal("Shared Spaces terminal", &ClientError::Unreachable, now),
    ];
    let listing_details = listings
        .iter()
        .map(|l| sui::listing_details(l, &galaxies, now));
    windows.extend(listing_details);
    windows.extend(stories.iter().map(|s| sui::story_details(s, &galaxies)));
    windows.extend(spaces.iter().map(|s| sui::space_details(s, now)));

    for (sui_id, mut window) in (FIRST_WINDOW_ID..).zip(windows) {
        window.sui_id = sui_id;
        let page = OpenPage::build(&open_page(&window));
        let expected = match window.kind() {
            SuiKind::ListBox => "Script.listBox",
            SuiKind::MessageBox => "Script.messageBox",
            other => panic!("no terminal shows a {other:?}"),
        };
        assert_eq!(page.page_name, expected);
        assert_eq!(page.page_id, sui_id as i32);
        assert_eq!(page.title, window.title);
        assert_eq!(page.prompt, window.prompt);
        assert_eq!(page.items, window.items);
        assert_eq!(page.ok_label, window.ok_label);
        assert_eq!(page.cancel_label, window.cancel_label);
    }
}
