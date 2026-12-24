//! Names of keys and buttons, as in the kernel's `input-event-codes.h`.

/// One name and its code per line. The first name of a code is the usual one.
const TABLE: &str = include_str!("keys.txt");

/// The highest code that the kernel can report.
pub const HIGHEST: u16 = 0x2ff;

fn table() -> impl Iterator<Item = (&'static str, u16)> {
    TABLE.lines().filter_map(|line| {
        let (name, code) = line.split_once(' ')?;
        Some((name, code.parse().ok()?))
    })
}

pub fn code(name: &str) -> Option<u16> {
    let mut found = table().filter(|(known, _)| *known == name);
    found.next().map(|(_, code)| code)
}

pub fn name(code: u16) -> Option<&'static str> {
    let mut found = table().filter(|(_, known)| *known == code);
    found.next().map(|(name, _)| name)
}

/// The name, or the number if there is none.
pub fn label(code: u16) -> String {
    name(code).map_or_else(|| code.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_of_the_table_is_used() {
        assert_eq!(table().count(), TABLE.lines().count());
        assert_eq!(table().count(), 646);
        for (known, number) in table() {
            assert!((1..=HIGHEST).contains(&number), "{known}");
            assert_eq!(code(known), Some(number), "{known}");
            assert_eq!(code(name(number).unwrap()), Some(number), "{known}");
        }
    }

    #[test]
    fn knows_the_names_that_other_tools_print() {
        assert_eq!(code("BTN_EXTRA"), Some(276));
        assert_eq!(code("BTN_SIDE"), Some(275));
        assert_eq!(code("KEY_F13"), Some(183));
        assert_eq!(code("KEY_RIGHTCTRL"), Some(97));
        // Several names can share a code.
        assert_eq!(code("BTN_MOUSE"), Some(272));
        assert_eq!(name(272), Some("BTN_LEFT"));
        assert_eq!(code("BTN_A"), Some(304));
        assert_eq!(name(304), Some("BTN_SOUTH"));
    }

    #[test]
    fn rejects_what_is_not_a_key() {
        for unknown in [
            "",
            "btn_extra",
            "BTN_EXTRA ",
            "KEY_RESERVED",
            "KEY_MAX",
            "276",
        ] {
            assert_eq!(code(unknown), None, "{unknown}");
        }
        assert_eq!(name(0), None);
        assert_eq!(label(276), "BTN_EXTRA");
        assert_eq!(label(84), "84");
    }
}
