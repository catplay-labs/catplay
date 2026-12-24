use std::{
    fs::{self, OpenOptions},
    io::Write,
    sync::OnceLock,
};

use log::info;
use macaddr::MacAddr6;

pub const PHONE_PRIORITY_FILE: &str = "/persist/phone_priority.txt";

fn parse_phone_priority(text: &str) -> Vec<MacAddr6> {
    let mut phones = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Ok(mac) = line.parse::<MacAddr6>() else {
            continue;
        };
        if !phones.contains(&mac) {
            phones.push(mac);
        }
    }
    phones
}

/// Returns iPhone Bluetooth addresses in preferred connection order.
///
/// The list is read once per process startup. A missing or empty file falls
/// back to the normal last-connected behavior.
pub fn phone_priority() -> &'static [MacAddr6] {
    static PRIORITY: OnceLock<Vec<MacAddr6>> = OnceLock::new();
    PRIORITY.get_or_init(|| {
        fs::read_to_string(PHONE_PRIORITY_FILE)
            .map(|text| parse_phone_priority(&text))
            .unwrap_or_default()
    })
}

/// Returns the priority entries followed by any additional fallback phones,
/// without duplicates.
pub fn ordered_candidates(priority: &[MacAddr6], fallbacks: impl IntoIterator<Item = Option<MacAddr6>>) -> Vec<MacAddr6> {
    let mut candidates = priority.to_vec();
    for mac in fallbacks.into_iter().flatten() {
        if !candidates.contains(&mac) {
            candidates.push(mac);
        }
    }
    candidates
}

/// Records a newly connected iPhone in the priority list if it is not already there.
pub fn remember_phone_priority(mac: MacAddr6) {
    let existing = fs::read_to_string(PHONE_PRIORITY_FILE).unwrap_or_default();
    if parse_phone_priority(&existing).contains(&mac) {
        return;
    }
    let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(PHONE_PRIORITY_FILE)
    else {
        return;
    };
    if writeln!(file, "{mac}").is_ok() {
        info!("Added iPhone peer {mac} to phone priority list");
    }
}

#[cfg(test)]
mod tests {
    use super::{ordered_candidates, parse_phone_priority};
    use macaddr::MacAddr6;

    #[test]
    fn parses_comments_blanks_duplicates_and_invalid_lines() {
        let text = "# preferred order\n\
                    D4:FF:1A:48:8D:76\n\
                    \n\
                    aa:bb:cc:dd:ee:ff # second\n\
                    D4:FF:1A:48:8D:76\n\
                    invalid\n";
        assert_eq!(
            parse_phone_priority(text),
            vec![
                "D4:FF:1A:48:8D:76".parse::<MacAddr6>().unwrap(),
                "AA:BB:CC:DD:EE:FF".parse::<MacAddr6>().unwrap(),
            ]
        );
    }

    #[test]
    fn empty_text_is_empty() {
        assert!(parse_phone_priority("").is_empty());
    }

    #[test]
    fn ordered_candidates_preserve_priority_and_deduplicate_fallbacks() {
        let first = "AA:BB:CC:DD:EE:FF".parse::<MacAddr6>().unwrap();
        let second = "11:22:33:44:55:66".parse::<MacAddr6>().unwrap();
        let fallback = "22:33:44:55:66:77".parse::<MacAddr6>().unwrap();
        assert_eq!(
            ordered_candidates(&[first, second], [Some(second), Some(fallback)]),
            vec![first, second, fallback]
        );
    }
}
