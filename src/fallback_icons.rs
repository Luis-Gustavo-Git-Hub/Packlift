//! A small set of original icons used when an application ships no icon.
//! Selection is stable per application identity so the icon does not change
//! between launches.

pub const ICON_COUNT: usize = 16;

pub fn icon_index(identity: &str) -> usize {
    let hash = identity.bytes().fold(2_166_136_261u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
    });
    hash as usize % ICON_COUNT
}

pub fn icon_svg(identity: &str) -> &'static [u8] {
    icon_svg_at(icon_index(identity))
}

pub fn icon_svg_at(index: usize) -> &'static [u8] {
    match index % ICON_COUNT {
        0 => include_bytes!("../data/fallback-icons/icon-01.svg"),
        1 => include_bytes!("../data/fallback-icons/icon-02.svg"),
        2 => include_bytes!("../data/fallback-icons/icon-03.svg"),
        3 => include_bytes!("../data/fallback-icons/icon-04.svg"),
        4 => include_bytes!("../data/fallback-icons/icon-05.svg"),
        5 => include_bytes!("../data/fallback-icons/icon-06.svg"),
        6 => include_bytes!("../data/fallback-icons/icon-07.svg"),
        7 => include_bytes!("../data/fallback-icons/icon-08.svg"),
        8 => include_bytes!("../data/fallback-icons/icon-09.svg"),
        9 => include_bytes!("../data/fallback-icons/icon-10.svg"),
        10 => include_bytes!("../data/fallback-icons/icon-11.svg"),
        11 => include_bytes!("../data/fallback-icons/icon-12.svg"),
        12 => include_bytes!("../data/fallback-icons/icon-13.svg"),
        13 => include_bytes!("../data/fallback-icons/icon-14.svg"),
        14 => include_bytes!("../data/fallback-icons/icon-15.svg"),
        _ => include_bytes!("../data/fallback-icons/icon-16.svg"),
    }
}

#[cfg(test)]
mod tests {
    use super::{icon_index, icon_svg, ICON_COUNT};
    use std::collections::BTreeSet;

    #[test]
    fn fallback_icons_are_stable_and_distributed_across_the_set() {
        assert_eq!(icon_index("org.example.App"), icon_index("org.example.App"));
        assert_ne!(icon_svg("org.example.App"), icon_svg("org.example.Other"));
        let selections = (0..64)
            .map(|number| icon_index(&format!("app-{number}")))
            .collect::<BTreeSet<_>>();
        assert_eq!(ICON_COUNT, 16);
        assert_eq!(selections.len(), ICON_COUNT);
    }
}
