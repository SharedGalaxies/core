//! Simulated SWG Source (`20100225-17:43`) wire client for end-to-end verification.

pub use sg_adapter_restoration::test_client::{
    ClientLogin, ClientObject, ClientScene, ClientWorld, Correction, HeardChat, InstalledClient,
    Place, SeenEmote, Sighting, SimulatedClient, WornItem,
};

use crate::dialect::SwgSourceDialect;

/// A simulated SWG Source (`20100225-17:43`) client speaking SOE UDP v2 with compressed
/// `i16`/`i8` transforms and 35-field `CREO6` baselines.
pub type SwgSourceTestClient = SimulatedClient<SwgSourceDialect>;

/// What the SWG Source client has of the classic content. A table of its own, so that a template the
/// two forks do not share cannot pass unnoticed.
impl InstalledClient for SwgSourceDialect {
    const TEMPLATES: &'static [(u32, &'static str)] = &[
        (
            0x0564_791D,
            "object/creature/player/shared_wookiee_male.iff",
        ),
        (0x0BF9_CD9C, "object/creature/player/shared_rodian_male.iff"),
        (0x0C54_01EE, "object/cell/shared_cell.iff"),
        (
            0x1D52_730E,
            "object/creature/player/shared_bothan_female.iff",
        ),
        (
            0x2B7E_916A,
            "object/tangible/wearables/pants/shared_pants_s01.iff",
        ),
        (
            0x4CC6_4E08,
            "object/tangible/wearables/jacket/shared_jacket_s02.iff",
        ),
        (0x619B_AE21, "object/player/shared_player.iff"),
        (
            0x766A_BB5A,
            "object/tangible/wearables/robe/shared_robe_s01.iff",
        ),
        (
            0x7CD9_24F2,
            "object/tangible/wearables/shirt/shared_shirt_s03.iff",
        ),
        (
            0x8497_52DC,
            "object/creature/player/shared_twilek_female.iff",
        ),
        (0xAF1D_C1A1, "object/creature/player/shared_human_male.iff"),
        (
            0xC357_CC35,
            "object/tangible/wearables/boots/shared_boots_s05.iff",
        ),
        (0xE204_A556, "object/creature/player/shared_zabrak_male.iff"),
        (
            0xE2A7_C8E0,
            "object/building/player/city/shared_cantina_tatooine.iff",
        ),
        (0xF280_E27B, "object/creature/player/shared_twilek_male.iff"),
        (
            0xFFFF_BBE9,
            "object/creature/player/shared_human_female.iff",
        ),
    ];
}
