use std::fmt;

use semver::Version;

pub const CHANNELS: [Channel; 3] = [Channel::Stable, Channel::Beta, Channel::Nightly];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    Stable,
    Beta,
    Nightly,
}

impl Channel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Nightly => "nightly",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "stable" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for Channel {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value).ok_or(())
    }
}

pub const AUTO_UPDATE_MODES: [AutoUpdateMode; 2] = [AutoUpdateMode::Notify, AutoUpdateMode::Off];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AutoUpdateMode {
    Notify,
    Off,
}

pub fn is_channel(value: &str) -> bool {
    Channel::parse(value).is_some()
}

pub fn is_auto_update_mode(value: &str) -> bool {
    matches!(value, "notify" | "off")
}

fn is_nightly_version(version: &Version) -> bool {
    let pre = version.pre.as_str();
    pre.split('.')
        .next()
        .is_some_and(|first| !first.is_empty() && first.starts_with("nightly"))
}

pub fn channel_accepts_version(channel: Channel, version: &Version) -> bool {
    let prerelease = !version.pre.is_empty();
    match channel {
        Channel::Stable => !prerelease,
        Channel::Beta => prerelease && !is_nightly_version(version),
        Channel::Nightly => is_nightly_version(version),
    }
}
