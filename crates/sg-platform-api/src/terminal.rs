//! What a player can open at an in-game terminal, and how they move through it.

use serde::{Deserialize, Serialize};
use sg_proto::{SuiButton, SuiOpen, SuiResponse};

use crate::sui::{self, RowAction, Window, FIRST_WINDOW_ID, MAX_ROWS};
use crate::{ClientError, Galaxy, Listing, Page, SpaceRow, SpaceStatus, Story, Tag};

/// A surface with an in-game window, as in `GET /api/v1/terminal/{surface}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    Communities,
    Holonet,
    Spaces,
}

/// What the terminal wants next.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Get this from the Platform and pass it to [`Terminal::loaded`].
    Fetch(Query),
    Show(SuiOpen),
    /// Ask for a visit token for this Space. If there is none, [`Terminal::refused`] says why.
    Enter {
        space_id: String,
    },
    Done,
}

/// Something that [`fetch`] gets from the Platform.
#[derive(Clone, Debug, PartialEq)]
pub enum Query {
    Tabs,
    /// `before` is [`Page::next`] of the page before.
    Listings {
        tab: Tag,
        before: Option<String>,
    },
    Stories {
        before: Option<String>,
    },
    Spaces,
}

/// The answer to a [`Query`]. The galaxies are there for their names.
#[derive(Clone, Debug, PartialEq)]
pub enum Loaded {
    Tabs(Vec<Tag>),
    Listings {
        galaxies: Vec<Galaxy>,
        page: Page<Listing>,
    },
    Stories {
        galaxies: Vec<Galaxy>,
        page: Page<Story>,
    },
    Spaces(Vec<SpaceRow>),
}

/// One player at one terminal. It does no I/O, so any Origin Adapter can drive it: carry out each
/// [`Step`] and report back.
///
/// The client closes a window when it is answered. Every window shown therefore gets a new ID, and
/// closing one leads back to the one it was opened from.
#[derive(Clone, Debug)]
pub struct Terminal {
    /// The windows on the way to the current one, which is last.
    path: Vec<View>,
    loading: Option<Query>,
    next_id: u32,
}

#[derive(Clone, Debug)]
struct View {
    window: Window,
    behind: Behind,
}

/// What the rows of a window stand for.
#[derive(Clone, Debug)]
enum Behind {
    Text,
    Tabs(Vec<Tag>),
    Listings {
        tab: Tag,
        galaxies: Vec<Galaxy>,
        page: Page<Listing>,
    },
    Stories {
        galaxies: Vec<Galaxy>,
        page: Page<Story>,
    },
    /// Those that can be entered, from the first one shown, and then those that the galaxy lacks
    /// something for, which are only named.
    Spaces(Vec<SpaceRow>),
}

impl Default for Terminal {
    fn default() -> Self {
        Self {
            path: Vec::new(),
            loading: None,
            next_id: FIRST_WINDOW_ID,
        }
    }
}

impl Terminal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts over at `surface`. Window IDs go on, so an answer to an earlier window cannot be taken
    /// for one to a new window.
    pub fn open(&mut self, surface: Surface) -> Step {
        self.path.clear();
        self.fetch(match surface {
            Surface::Communities => Query::Tabs,
            Surface::Holonet => Query::Stories { before: None },
            Surface::Spaces => Query::Spaces,
        })
    }

    /// Takes the answer to the last [`Step::Fetch`].
    pub fn loaded(&mut self, result: Result<Loaded, ClientError>, now_unix: u64) -> Step {
        let Some(query) = self.loading.take() else {
            return self.show();
        };
        let behind = match (query, result) {
            (Query::Tabs, Ok(Loaded::Tabs(tags))) => Behind::Tabs(tags),
            (Query::Listings { tab, .. }, Ok(Loaded::Listings { galaxies, mut page })) => {
                page.items.truncate(MAX_ROWS);
                Behind::Listings {
                    tab,
                    galaxies,
                    page,
                }
            }
            (Query::Stories { .. }, Ok(Loaded::Stories { galaxies, mut page })) => {
                page.items.truncate(MAX_ROWS);
                Behind::Stories { galaxies, page }
            }
            (Query::Spaces, Ok(Loaded::Spaces(mut rows))) => {
                rows.retain(|space| sui::may_enter(space) || sui::is_lacking(space));
                rows.sort_by_key(sui::is_lacking);
                Behind::Spaces(rows)
            }
            // What the directory refuses a player cannot help, so every failure reads the same.
            _ => return self.refused(&ClientError::Unreadable, now_unix),
        };
        self.enter_view(behind, now_unix)
    }

    /// Takes the player's answer to a window. One to any window but the current one, or without a
    /// row that exists, shows the current window again. While something is still loading, there is
    /// no window, and it asks for that again.
    pub fn answer(&mut self, response: &SuiResponse, now_unix: u64) -> Step {
        if let Some(query) = &self.loading {
            return Step::Fetch(query.clone());
        }
        let Some(view) = self.path.last() else {
            return Step::Done;
        };
        if response.sui_id != view.window.open.sui_id {
            return self.show();
        }
        if response.button != i32::from(SuiButton::Ok) || view.window.rows.is_empty() {
            self.path.pop();
            return self.show();
        }
        let chosen = response
            .selected_index
            .and_then(|row| usize::try_from(row).ok())
            .and_then(|row| Some((row, view.window.rows.get(row)?)));
        let Some((row, action)) = chosen else {
            return self.show();
        };
        // Rows stand for the data in order, and `More...` for what comes after it.
        match (&view.behind, action) {
            (Behind::Tabs(tags), RowAction::Tab(_)) => {
                let tab = tags[row].clone();
                self.fetch(Query::Listings { tab, before: None })
            }
            (Behind::Listings { tab, page, .. }, RowAction::More) => {
                let (tab, before) = (tab.clone(), page.next.clone());
                self.fetch(Query::Listings { tab, before })
            }
            (Behind::Listings { galaxies, page, .. }, _) => {
                let details = sui::listing_details(&page.items[row], galaxies, now_unix);
                self.tell(details)
            }
            (Behind::Stories { page, .. }, RowAction::More) => {
                let before = page.next.clone();
                self.fetch(Query::Stories { before })
            }
            (Behind::Stories { galaxies, page }, _) => {
                let details = sui::story_details(&page.items[row], galaxies);
                self.tell(details)
            }
            (Behind::Spaces(rows), RowAction::More) => {
                let rest = rows[MAX_ROWS..].to_vec();
                self.enter_view(Behind::Spaces(rest), now_unix)
            }
            (Behind::Spaces(rows), _) => {
                let space = &rows[row];
                let may_be_open = match space.status {
                    SpaceStatus::Open { .. } => true,
                    // It may have opened since the list was made. The Platform knows.
                    SpaceStatus::Scheduled { starts_at_unix, .. } => starts_at_unix <= now_unix,
                    SpaceStatus::Offline => false,
                };
                if may_be_open {
                    let space_id = space.space_id.clone();
                    return Step::Enter { space_id };
                }
                let details = sui::space_details(space, now_unix);
                self.tell(details)
            }
            _ => self.show(),
        }
    }

    /// Explains why [`Step::Enter`] brought no visit token. Closing it leads back to the list.
    pub fn refused(&mut self, error: &ClientError, now_unix: u64) -> Step {
        let title = self.title();
        self.tell(sui::refusal(&title, error, now_unix))
    }

    /// Tells the player something. Closing it leads back to where they were.
    pub fn explain(&mut self, text: &str) -> Step {
        let title = self.title();
        self.tell(sui::message(&title, text))
    }

    /// The name of a Space on the current list.
    pub fn space_name(&self, space_id: &str) -> Option<&str> {
        let Behind::Spaces(rows) = &self.path.last()?.behind else {
            return None;
        };
        let space = rows.iter().find(|space| space.space_id == space_id)?;
        Some(&space.name)
    }

    /// The window that waits for an answer.
    pub fn window_id(&self) -> Option<u32> {
        let view = self.path.last().filter(|_| self.loading.is_none())?;
        Some(view.window.open.sui_id)
    }

    /// Forgets where the player was.
    pub fn close(&mut self) {
        self.path.clear();
        self.loading = None;
    }

    fn title(&self) -> String {
        self.path.last().map_or_else(
            || "Shared Galaxies".to_owned(),
            |view| view.window.open.title.clone(),
        )
    }

    fn fetch(&mut self, query: Query) -> Step {
        self.loading = Some(query.clone());
        Step::Fetch(query)
    }

    fn enter_view(&mut self, behind: Behind, now_unix: u64) -> Step {
        let window = match &behind {
            Behind::Text => return self.show(),
            Behind::Tabs(tags) => sui::community_tabs(tags),
            Behind::Listings {
                tab,
                galaxies,
                page,
            } => sui::communities(tab, galaxies, &page.items, page.next.is_some()),
            Behind::Stories { galaxies, page } => {
                sui::holonet(galaxies, &page.items, page.next.is_some())
            }
            Behind::Spaces(rows) => sui::spaces(rows, now_unix, false),
        };
        self.path.push(View { window, behind });
        self.show()
    }

    fn tell(&mut self, open: SuiOpen) -> Step {
        self.path.push(View {
            window: Window {
                open,
                rows: Vec::new(),
            },
            behind: Behind::Text,
        });
        self.show()
    }

    /// Shows the current window under a new ID, or ends if there is none.
    fn show(&mut self) -> Step {
        let Some(view) = self.path.last_mut() else {
            return Step::Done;
        };
        view.window.open.sui_id = self.next_id;
        // The client reads an ID as an `i32`.
        self.next_id = if self.next_id == i32::MAX as u32 {
            FIRST_WINDOW_ID
        } else {
            self.next_id + 1
        };
        Step::Show(view.window.open.clone())
    }
}

/// Gets what a [`Step::Fetch`] asks for. `client` speaks for the galaxy whose players stand at the
/// terminal, so it needs that galaxy's adapter token.
#[cfg(feature = "client")]
pub async fn fetch(
    client: &crate::client::PlatformClient,
    query: &Query,
) -> Result<Loaded, ClientError> {
    use crate::client::{ListingQuery, StoryQuery};

    let limit = Some(MAX_ROWS as u32);
    Ok(match query {
        Query::Tabs => Loaded::Tabs(client.tags().await?),
        Query::Listings { tab, before } => {
            let listings = ListingQuery {
                tag: Some(tab.id.clone()),
                limit,
                before: before.clone(),
                ..Default::default()
            };
            Loaded::Listings {
                galaxies: client.galaxies().await?,
                page: client.communities(&listings).await?,
            }
        }
        Query::Stories { before } => {
            let stories = StoryQuery {
                limit,
                before: before.clone(),
                ..Default::default()
            };
            Loaded::Stories {
                galaxies: client.galaxies().await?,
                page: client.holonet(&stories).await?,
            }
        }
        Query::Spaces => Loaded::Spaces(client.terminal_spaces().await?),
    })
}
