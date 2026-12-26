//! Release tag grammar and order, kept identical to
//! `packages/contracts/releaseChannels.mjs` (`isReleaseTagForChannel`,
//! `parseNightlyTag`, `compareSemverTags`). Drill tags are never offered.

use std::cmp::Ordering;
use std::fmt;

/// Compile the same identity into the app and its out-of-process installer.
/// A fallback crate version is display-only, never proof of a release.
pub const APP_VERSION: &str = match option_env!("EVB_APP_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Channel {
    Stable,
    Nightly,
}

/// `vMAJOR.MINOR.PATCH` or `vMAJOR.MINOR.PATCH-nightly.YYYYMMDD.N` with N in 1..=99.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReleaseTag {
    text: String,
    nightly: Option<(u32, u8)>,
}

impl ReleaseTag {
    /// Parses a distributable tag such as `v0.1.630`.
    pub fn parse_tag(tag: &str) -> Option<Self> {
        let rest = tag.strip_prefix('v')?;
        let (base, nightly) = match rest.split_once('-') {
            None => (rest, None),
            Some((base, suffix)) => (base, Some(parse_nightly_suffix(suffix)?)),
        };
        let mut parts = base.split('.');
        let base = [parts.next()?, parts.next()?, parts.next()?];
        if parts.next().is_some() || !base.iter().all(|part| is_decimal(part)) {
            return None;
        }
        Some(Self {
            text: tag.to_owned(),
            nightly,
        })
    }

    /// Parses an application version such as `0.1.630` (the tag without `v`).
    pub fn parse_version(version: &str) -> Option<Self> {
        if version.starts_with('v') {
            return None;
        }
        Self::parse_tag(&format!("v{version}"))
    }

    /// The running application's version, from the compile-time `EVB_APP_VERSION`
    /// (the release version without `v`). The app and its update helpers share it.
    pub fn this_build() -> Option<Self> {
        option_env!("EVB_APP_VERSION").and_then(Self::parse_version)
    }

    /// The series reserved for the private feed: Next `0.0.1-nightly.*` and
    /// EVB Viewer `999.0.1` to `999.0.65535` (`isPrivateDrillVersion`).
    #[cfg(feature = "rehearsal-feed")]
    pub fn is_rehearsal(&self) -> bool {
        if self.nightly.is_some() {
            return self.version().starts_with("0.0.1-");
        }
        self.version()
            .strip_prefix("999.0.")
            .and_then(|patch| patch.parse::<u16>().ok())
            .is_some_and(|patch| patch > 0)
    }

    fn base_parts(&self) -> impl Iterator<Item = &str> {
        self.version().split(['.', '-']).take(3)
    }

    pub fn channel(&self) -> Channel {
        if self.nightly.is_some() {
            Channel::Nightly
        } else {
            Channel::Stable
        }
    }

    /// Both products use dated versions. Only Next has its own app identity.
    pub fn github_tag(&self, product: Channel) -> String {
        match (product, self.channel()) {
            (_, Channel::Stable) => self.to_string(),
            (Channel::Stable, Channel::Nightly) => format!("native-{self}"),
            (Channel::Nightly, Channel::Nightly) => format!("next-{self}"),
        }
    }

    pub fn as_tag(&self) -> &str {
        &self.text
    }

    /// The version electron-builder writes into `latest*.yml` and file names.
    pub fn version(&self) -> &str {
        &self.text[1..]
    }
}

impl fmt::Display for ReleaseTag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

impl Ord for ReleaseTag {
    fn cmp(&self, other: &Self) -> Ordering {
        for (left, right) in self.base_parts().zip(other.base_parts()) {
            let order = compare_digits(left, right);
            if order != Ordering::Equal {
                return order;
            }
        }
        match (&self.nightly, &other.nightly) {
            (None, None) => Ordering::Equal,
            // A Stable release sorts above every Nightly of the same base.
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some((left_date, left_slot)), Some((right_date, right_slot))) => {
                left_date.cmp(right_date).then(left_slot.cmp(right_slot))
            }
        }
    }
}

impl PartialOrd for ReleaseTag {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `0|[1-9][0-9]*`: the grammar has no padding, so length orders before digits.
fn is_decimal(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && (value == "0" || !value.starts_with('0'))
}

fn compare_digits(left: &str, right: &str) -> Ordering {
    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
}

fn parse_nightly_suffix(suffix: &str) -> Option<(u32, u8)> {
    let rest = suffix.strip_prefix("nightly.")?;
    let (date, slot) = rest.split_once('.')?;
    if date.len() != 8
        || !date.bytes().all(|byte| byte.is_ascii_digit())
        || date < "20260101"
        || !is_calendar_date(date)
    {
        return None;
    }
    if slot.is_empty()
        || slot.len() > 2
        || slot.starts_with('0')
        || !slot.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((date.parse().ok()?, slot.parse().ok()?))
}

fn is_calendar_date(date: &str) -> bool {
    let (Ok(year), Ok(month), Ok(day)) = (
        date[0..4].parse::<u32>(),
        date[4..6].parse::<u32>(),
        date[6..8].parse::<u32>(),
    ) else {
        return false;
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(text: &str) -> ReleaseTag {
        ReleaseTag::parse_tag(text).unwrap_or_else(|| panic!("{text} should parse"))
    }

    #[test]
    fn grammar_matches_release_channels_contract() {
        for valid in [
            "v0.1.630",
            "v10.0.0",
            "v0.1.631-nightly.20261219.1",
            "v0.1.631-nightly.20280229.99",
        ] {
            assert!(ReleaseTag::parse_tag(valid).is_some(), "{valid}");
        }
        for invalid in [
            "0.1.630",
            "v0.1",
            "v0.01.630",
            "v0.1.630.1",
            "v0.1.630-beta.1",
            "v0.1.631-nightly.20251231.1",
            "v0.1.631-nightly.20261301.1",
            "v0.1.631-nightly.20270229.1",
            "v0.1.631-nightly.20261219.0",
            "v0.1.631-nightly.20261219.100",
            "v0.1.631-nightly.20261219.01",
            "v0.0.0-drill.1",
            "v0.0.0-nightly.drill.1",
            "v0.1.630+build",
        ] {
            assert!(ReleaseTag::parse_tag(invalid).is_none(), "{invalid}");
        }
        assert_eq!(ReleaseTag::parse_version("0.1.630"), Some(tag("v0.1.630")));
        assert_eq!(ReleaseTag::parse_version("v0.1.630"), None);
    }

    #[test]
    fn order_matches_compare_semver_tags() {
        let ascending = [
            "v0.1.629",
            "v0.1.630-nightly.20261219.2",
            "v0.1.630-nightly.20261219.9",
            "v0.1.630-nightly.20261220.1",
            "v0.1.630",
            "v0.1.631-nightly.20261219.1",
            "v0.1.631",
            "v0.1.638-nightly.20261225.1",
            "v0.2.0",
            "v0.2.1-nightly.20261226.1",
            "v0.2.1",
            "v0.10.0",
            "v1.0.0",
            "v999.0.1",
        ];
        for pair in ascending.windows(2) {
            assert!(tag(pair[0]) < tag(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        assert_eq!(tag("v0.1.630").channel(), Channel::Stable);
        assert_eq!(
            tag("v0.1.631-nightly.20261219.1").channel(),
            Channel::Nightly
        );
        assert_eq!(
            tag("v0.1.631-nightly.20261219.1").version(),
            "0.1.631-nightly.20261219.1"
        );
    }
}
