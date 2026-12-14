// Catalog of actual mission scripts observed running in VISE's 1.0.2.1 tests.
// Source: https://github.com/letilav0/VISE/blob/main/plugins/vise-menu/src/mission_replay.hpp
// This deliberately excludes launcher scripts and untested mappings.
const MISSIONS: &[(&str, &str)] = &[
    ("introbankaccount", "Missão: Buck Me"),
    ("mny_car_live", "Missão: Company Cars"),
    ("credit_check", "Missão: Credit Check"),
    ("billionairefun", "Missão: Day Release"),
    ("billionairewheelchairescape", "Missão: Discharge Time"),
    ("keysbosscleanup", "Missão: Don Gone"),
    ("safehousemovefurniture", "Missão: Feng Shui"),
    ("gone_fishing", "Missão: Gone Fishing"),
    ("keysbossradarstation", "Missão: Hey Arnold!"),
    ("billionairehouseattack", "Missão: Home Sweet Home"),
    ("keysbossshoprent", "Missão: Lab Fees"),
    ("introprologue", "Missão: Prologue"),
    ("hangoutpartnerkeyscookout", "Missão: Recalibration"),
    ("slam_dunk", "Missão: Slam Dunk"),
    ("introairboat", "Missão: Swamped"),
    ("billionairepickup", "Missão: Tourist Trap"),
    ("keysbosscarcollateral", "Missão: Unwanted Attention"),
];

pub fn label_for_script(hash: u32) -> Option<&'static str> {
    MISSIONS
        .iter()
        .find(|(key, _)| joaat(key) == hash)
        .map(|(_, label)| *label)
}

pub fn joaat(key: &str) -> u32 {
    let mut out = 0u32;
    for byte in key.bytes() {
        out = out.wrapping_add(u32::from(byte));
        out = out.wrapping_add(out << 10);
        out ^= out >> 6;
    }
    out = out.wrapping_add(out << 3);
    out ^= out >> 11;
    out.wrapping_add(out << 15)
}

#[cfg(test)]
#[test]
fn known_hash_uses_rockstar_joaat() {
    assert_eq!(joaat("mtl_wake"), 0x3c9b93b4);
}
