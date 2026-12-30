//! Server-Driven UI windows as the client's standard `Script.*` pages.

use sg_proto::{SuiButton, SuiKind, SuiOpen, SuiResponse};

use crate::wire::{DeltaVec, SuiCommand, SuiCreatePageMessage, SuiEventNotification, SuiStep};
use crate::wire::{SUI_CLOSED_CANCEL, SUI_CLOSED_OK};

const TITLE: &str = "bg.caption.lblTitle";
const PROMPT: &str = "Prompt.lblPrompt";
const OK: &str = "btnOk";
const CANCEL: &str = "btnCancel";
const LIST: &str = "List.lstList";
const LIST_DATA: &str = "List.dataList";
const INPUT: &str = "txtInput";
const INPUT_COMBO: &str = "cmbInput";
const TEXT: &str = "Text";
const VISIBLE: &str = "Visible";
const ENABLED: &str = "Enabled";
const SELECTED_ROW: &str = "SelectedRow";
const LOCAL_TEXT: &str = "LocalText";
const MAX_LENGTH: &str = "MaxLength";
/// `Vector::maxXYZ`, which the client reads as "no location".
const NOWHERE: [f32; 3] = [f32::MAX; 3];

/// Builds the page that shows `open`.
///
/// The page id is the window's `sui_id`, which is unique per visit and so per client.
pub fn open_page(open: &SuiOpen) -> SuiCreatePageMessage {
    let mut commands = vec![
        SuiCommand::set_property(TITLE, TEXT, &open.title),
        SuiCommand::set_property(PROMPT, TEXT, &open.prompt),
    ];
    for (button, label) in [(OK, &open.ok_label), (CANCEL, &open.cancel_label)] {
        if label.is_empty() {
            commands.push(SuiCommand::set_property(button, ENABLED, "False"));
            commands.push(SuiCommand::set_property(button, VISIBLE, "False"));
        } else {
            commands.push(SuiCommand::set_property(button, TEXT, label));
        }
    }

    // Both closing events report the same properties, so an answer reads the same either way.
    let kind = SuiKind::try_from(open.kind).unwrap_or(SuiKind::MessageBox);
    let (page_name, reported): (_, &[(&str, &str)]) = match kind {
        SuiKind::ListBox => {
            commands.push(SuiCommand::clear_data_source(LIST_DATA));
            for (index, item) in open.items.iter().enumerate() {
                let row_name = index.to_string();
                commands.push(SuiCommand::add_data_item(LIST_DATA, "Name", &row_name));
                commands.push(SuiCommand::set_property(
                    &format!("{LIST_DATA}.{row_name}"),
                    TEXT,
                    item,
                ));
            }
            ("Script.listBox", &[(LIST, SELECTED_ROW)])
        }
        SuiKind::InputBox => {
            commands.push(SuiCommand::set_property(INPUT_COMBO, ENABLED, "False"));
            commands.push(SuiCommand::set_property(INPUT_COMBO, VISIBLE, "False"));
            if open.max_input_length > 0 {
                let limit = open.max_input_length.to_string();
                commands.push(SuiCommand::set_property(INPUT, MAX_LENGTH, &limit));
            }
            ("Script.inputBox", &[(INPUT, LOCAL_TEXT)])
        }
        SuiKind::MessageBox | SuiKind::Unspecified => ("Script.messageBox", &[]),
    };
    commands.push(SuiCommand::subscribe(SUI_CLOSED_OK, reported));
    commands.push(SuiCommand::subscribe(SUI_CLOSED_CANCEL, reported));

    SuiCreatePageMessage {
        page_id: open.sui_id as i32,
        page_name: page_name.into(),
        commands,
        associated_object: 0,
        associated_location: NOWHERE,
        max_range: 0.0,
    }
}

/// Reads the player's answer to a window of the given kind that [`open_page`] built.
pub fn page_answer(kind: SuiKind, event: &SuiEventNotification) -> SuiResponse {
    let value = event.properties.0.first().map_or("", |value| &value.0);
    SuiResponse {
        sui_id: event.page_id as u32,
        button: match event.event_index {
            0 => SuiButton::Ok,
            _ => SuiButton::Cancel,
        }
        .into(),
        // The client reports -1 when no row is selected.
        selected_index: match kind {
            SuiKind::ListBox => value.parse().ok(),
            _ => None,
        },
        input_text: match kind {
            SuiKind::InputBox => value.to_owned(),
            _ => String::new(),
        },
    }
}

/// An open page as the simulated client shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenPage {
    pub page_id: i32,
    pub page_name: String,
    pub title: String,
    pub prompt: String,
    pub items: Vec<String>,
    pub ok_label: String,
    pub cancel_label: String,
    pub max_input_length: Option<u32>,
    subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq)]
struct Subscription {
    event: u8,
    properties: Vec<(String, String)>,
}

impl OpenPage {
    /// Applies the page's commands in order, as the client does.
    pub fn build(message: &SuiCreatePageMessage) -> Self {
        let mut page = Self {
            page_id: message.page_id,
            page_name: message.page_name.clone(),
            ..Default::default()
        };
        for step in message.commands.iter().filter_map(SuiCommand::step) {
            match step {
                SuiStep::ClearDataSource => page.items.clear(),
                SuiStep::AddDataItem { .. } => {}
                SuiStep::SetProperty {
                    widget,
                    property,
                    value,
                } => match (widget, property) {
                    (TITLE, TEXT) => page.title = value.into(),
                    (PROMPT, TEXT) => page.prompt = value.into(),
                    (OK, TEXT) => page.ok_label = value.into(),
                    (CANCEL, TEXT) => page.cancel_label = value.into(),
                    (INPUT, MAX_LENGTH) => page.max_input_length = value.parse().ok(),
                    (w, TEXT)
                        if w.starts_with(LIST_DATA)
                            && w.as_bytes().get(LIST_DATA.len()) == Some(&b'.') =>
                    {
                        page.items.push(value.into());
                    }
                    _ => {}
                },
                SuiStep::Subscribe { event, properties } => page.subscriptions.push(Subscription {
                    event,
                    properties: properties
                        .into_iter()
                        .map(|(widget, property)| (widget.into(), property.into()))
                        .collect(),
                }),
            }
        }
        page
    }

    /// What the client sends when the player presses `button`, or `None` if the page did not ask
    /// to be told.
    pub fn answer(
        &self,
        button: SuiButton,
        selected: Option<u32>,
        text: &str,
    ) -> Option<SuiEventNotification> {
        let event = match button {
            SuiButton::Ok => SUI_CLOSED_OK,
            SuiButton::Cancel | SuiButton::Unspecified => SUI_CLOSED_CANCEL,
        };
        let index = self.subscriptions.iter().position(|s| s.event == event)?;
        let properties = self.subscriptions[index]
            .properties
            .iter()
            .map(|(_, property)| match property.as_str() {
                SELECTED_ROW => selected.map_or("-1".into(), |row| row.to_string()),
                LOCAL_TEXT => text.to_owned(),
                _ => String::new(),
            })
            .map(Into::into)
            .collect();
        Some(SuiEventNotification {
            page_id: self.page_id,
            event_index: index as i32,
            properties: DeltaVec(properties),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(kind: SuiKind) -> SuiOpen {
        SuiOpen {
            sui_id: 4,
            kind: kind.into(),
            title: "Directory".into(),
            prompt: "Who?".into(),
            items: vec!["Han".into(), "Leia".into()],
            max_input_length: 32,
            ok_label: "Pick".into(),
            cancel_label: String::new(),
        }
    }

    #[test]
    fn a_list_box_shows_its_items_and_reports_the_selected_row() {
        let page = OpenPage::build(&open_page(&window(SuiKind::ListBox)));
        assert_eq!(page.page_name, "Script.listBox");
        assert_eq!((&*page.title, &*page.prompt), ("Directory", "Who?"));
        assert_eq!(page.items, ["Han", "Leia"]);
        assert_eq!((&*page.ok_label, &*page.cancel_label), ("Pick", ""));

        let answer = page.answer(SuiButton::Ok, Some(1), "").unwrap();
        let response = page_answer(SuiKind::ListBox, &answer);
        assert_eq!(response.sui_id, 4);
        assert_eq!(response.button, i32::from(SuiButton::Ok));
        assert_eq!(response.selected_index, Some(1));

        let nothing = page.answer(SuiButton::Ok, None, "").unwrap();
        assert_eq!(page_answer(SuiKind::ListBox, &nothing).selected_index, None);
    }

    #[test]
    fn an_input_box_limits_and_reports_its_text() {
        let page = OpenPage::build(&open_page(&window(SuiKind::InputBox)));
        assert_eq!(page.page_name, "Script.inputBox");
        assert_eq!(page.max_input_length, Some(32));
        let answer = page.answer(SuiButton::Ok, None, "greedo").unwrap();
        assert_eq!(page_answer(SuiKind::InputBox, &answer).input_text, "greedo");
    }

    #[test]
    fn a_message_box_can_be_cancelled() {
        let page = OpenPage::build(&open_page(&window(SuiKind::MessageBox)));
        assert_eq!(page.page_name, "Script.messageBox");
        let answer = page.answer(SuiButton::Cancel, None, "").unwrap();
        let response = page_answer(SuiKind::MessageBox, &answer);
        assert_eq!(response.button, i32::from(SuiButton::Cancel));
        assert_eq!(response.input_text, "");
    }
}
