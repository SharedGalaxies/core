//! Server-Driven UI pages.

use super::archive::{Archive, ArchiveReader, ArchiveWriter, Unicode, Vec3, WireError};
use super::containers::DeltaVec;
use super::GameWire;

/// `SuiCommand` types used by the standard pages.
mod kind {
    pub const CLEAR_DATA_SOURCE: u8 = 1;
    pub const SET_PROPERTY: u8 = 3;
    pub const ADD_DATA_ITEM: u8 = 4;
    pub const SUBSCRIBE_TO_EVENT: u8 = 5;
}

/// Event types a page can report.
pub(crate) const SUI_CLOSED_OK: u8 = 9;
pub(crate) const SUI_CLOSED_CANCEL: u8 = 10;

/// One step in building a page: a type, wide parameters and narrow parameters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SuiCommand {
    pub kind: u8,
    pub wide: Vec<Unicode>,
    /// The target widget, then the parameters.
    pub narrow: Vec<String>,
}

/// What a [`SuiCommand`] does, decoded from its parameters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SuiStep<'a> {
    ClearDataSource,
    SetProperty {
        widget: &'a str,
        property: &'a str,
        value: &'a str,
    },
    AddDataItem {
        source: &'a str,
        value: &'a str,
    },
    /// Asks for the listed widget properties when `event` happens.
    Subscribe {
        event: u8,
        properties: Vec<(&'a str, &'a str)>,
    },
}

impl SuiCommand {
    pub fn clear_data_source(source: &str) -> Self {
        Self {
            kind: kind::CLEAR_DATA_SOURCE,
            wide: Vec::new(),
            narrow: vec![source.into()],
        }
    }

    pub fn set_property(widget: &str, property: &str, value: &str) -> Self {
        Self {
            kind: kind::SET_PROPERTY,
            wide: vec![value.into()],
            narrow: vec![widget.into(), property.into()],
        }
    }

    pub fn add_data_item(source: &str, name: &str, value: &str) -> Self {
        Self {
            kind: kind::ADD_DATA_ITEM,
            wide: vec![value.into()],
            narrow: vec![source.into(), name.into()],
        }
    }

    /// Subscribes the page itself to a closing `event`, reporting `properties` with it.
    pub(crate) fn subscribe(event: u8, properties: &[(&str, &str)]) -> Self {
        let mut narrow = vec![
            String::new(),
            char::from(event).to_string(),
            "handleSharedSpaceSui".into(),
        ];
        for (widget, property) in properties {
            narrow.push((*widget).into());
            narrow.push((*property).into());
        }
        Self {
            kind: kind::SUBSCRIBE_TO_EVENT,
            wide: Vec::new(),
            narrow,
        }
    }

    /// Decodes the command, or `None` if it is malformed or not used by the standard pages.
    pub(crate) fn step(&self) -> Option<SuiStep<'_>> {
        let narrow = |index: usize| self.narrow.get(index).map(String::as_str);
        let wide = || self.wide.first().map(|text| text.0.as_str());
        Some(match self.kind {
            kind::CLEAR_DATA_SOURCE => SuiStep::ClearDataSource,
            kind::SET_PROPERTY => SuiStep::SetProperty {
                widget: narrow(0)?,
                property: narrow(1)?,
                value: wide()?,
            },
            kind::ADD_DATA_ITEM => SuiStep::AddDataItem {
                source: narrow(0)?,
                value: wide()?,
            },
            kind::SUBSCRIBE_TO_EVENT => SuiStep::Subscribe {
                event: *narrow(1)?.as_bytes().first()?,
                properties: self
                    .narrow
                    .get(3..)?
                    .chunks_exact(2)
                    .map(|pair| (pair[0].as_str(), pair[1].as_str()))
                    .collect(),
            },
            _ => return None,
        })
    }
}

impl Archive for SuiCommand {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.kind.put(writer);
        self.wide.put(writer);
        self.narrow.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            kind: Archive::get(reader)?,
            wide: Archive::get(reader)?,
            narrow: Archive::get(reader)?,
        })
    }
}

archive_struct! {
    /// Opens a page on the client.
    ///
    /// The fields are those of `SuiPageData`, which the message carries as its only member.
    pub struct SuiCreatePageMessage {
        pub page_id: i32,
        pub page_name: String,
        pub commands: Vec<SuiCommand>,
        /// The page closes when the player walks `max_range` away from this object, if any.
        pub associated_object: u64,
        pub associated_location: Vec3,
        pub max_range: f32,
    }

    /// Reports an event the page subscribed to, with the values of the subscribed properties.
    ///
    /// Wire type in `SuiEventNotification.h` is `AutoDeltaVector<Unicode::String>` (`DeltaVec`),
    /// which carries a 4-byte baseline update counter after the element count.
    pub struct SuiEventNotification {
        pub page_id: i32,
        /// Index among the page's subscriptions.
        pub event_index: i32,
        pub properties: DeltaVec<Unicode>,
    }

    pub struct SuiForceClosePage {
        pub page_id: i32,
    }
}

impl GameWire for SuiCreatePageMessage {
    const NAME: &'static str = "SuiCreatePageMessage";
    const MEMBERS: u16 = 1;
}

game_messages! {
    SuiEventNotification = "SuiEventNotification",
    SuiForceClosePage = "SuiForceClosePage",
}
