//! Translation of emotes and postures between `sg-proto` and the game client.

use sg_proto::Posture;

use crate::wire::command;

/// Emote names of the `4.1.0.0` client in `social_types` order, whose numbers start at 1.
pub const RESTORATION_EMOTES: &str = include_str!("../data/social_types.txt");

/// The number of `emote` in a client's emote table.
pub fn social_type(emotes: &str, emote: &str) -> Option<u32> {
    let row = emotes
        .lines()
        .position(|known| known.eq_ignore_ascii_case(emote))?;
    u32::try_from(row + 1).ok()
}

/// The emote with the given number in a client's emote table.
pub fn emote_name(emotes: &str, social_type: u32) -> Option<&str> {
    let row = usize::try_from(social_type).ok()?.checked_sub(1)?;
    emotes.lines().nth(row)
}

const POSTURES: [(Posture, u8); 5] = [
    (Posture::Standing, 0),
    (Posture::Crouched, 1),
    (Posture::Prone, 2),
    (Posture::LyingDown, 7),
    (Posture::Sitting, 8),
];

/// The client's number for a posture given as its `sg-proto` value. Unknown postures stand.
pub fn posture_to_wire(posture: i32) -> u8 {
    POSTURES
        .iter()
        .find(|(known, _)| i32::from(*known) == posture)
        .map_or(0, |(_, wire)| *wire)
}

/// The posture with the client's number `wire`. Combat postures such as "dead" have none.
pub fn posture_from_wire(wire: u8) -> Option<Posture> {
    POSTURES
        .iter()
        .find(|(_, known)| *known == wire)
        .map(|(posture, _)| *posture)
}

/// The posture a client asks for with a queued command.
pub fn posture_for_command(hash: u32) -> Option<Posture> {
    match hash {
        command::STAND => Some(Posture::Standing),
        command::KNEEL => Some(Posture::Crouched),
        command::PRONE => Some(Posture::Prone),
        command::SIT => Some(Posture::Sitting),
        _ => None,
    }
}

/// The client command that asks for `posture`, if a player can request it.
pub fn command_for_posture(posture: Posture) -> Option<u32> {
    match posture {
        Posture::Standing => Some(command::STAND),
        Posture::Crouched => Some(command::KNEEL),
        Posture::Prone => Some(command::PRONE),
        Posture::Sitting => Some(command::SIT),
        Posture::LyingDown | Posture::Unspecified => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emotes_have_the_numbers_of_the_client_table() {
        for (emote, number) in [("bow", 44), ("dance", 86), ("wave", 365)] {
            assert_eq!(social_type(RESTORATION_EMOTES, emote), Some(number));
            assert_eq!(emote_name(RESTORATION_EMOTES, number), Some(emote));
        }
        assert_eq!(social_type(RESTORATION_EMOTES, "Wave"), Some(365));
        assert_eq!(social_type(RESTORATION_EMOTES, "teleport"), None);
        assert_eq!(emote_name(RESTORATION_EMOTES, 0), None);
        assert_eq!(emote_name(RESTORATION_EMOTES, 384), None);
    }

    #[test]
    fn postures_translate_both_ways() {
        for (posture, wire) in POSTURES {
            assert_eq!(posture_to_wire(posture.into()), wire);
            assert_eq!(posture_from_wire(wire), Some(posture));
        }
        assert_eq!(posture_to_wire(99), 0);
        assert_eq!(posture_from_wire(14), None);
        let sit = command_for_posture(Posture::Sitting).unwrap();
        assert_eq!(posture_for_command(sit), Some(Posture::Sitting));
    }
}
