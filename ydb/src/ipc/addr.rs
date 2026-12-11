use std::path::PathBuf;
use std::str::FromStr;

use crate::error::Error;

/// Default TCP port (same as libydb).
pub const DEFAULT_PORT: u16 = 3677;

/// IPC channel address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// `unix://path` (also `us://`, `uds://`): a Unix socket file.
    Unix(PathBuf),
    /// `unix-abstract://name` (also `uss://`): a Linux abstract Unix socket
    /// (no file is created).
    Abstract(String),
    /// `tcp://host:port`. The port defaults to 3677; an empty host means all
    /// interfaces for a publisher and localhost for a subscriber.
    Tcp {
        /// Host name or IP address.
        host: String,
        /// TCP port.
        port: u16,
    },
}

impl FromStr for Address {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        let bad = || Error::InvalidAddress(s.to_owned());
        let (scheme, rest) = s.split_once("://").ok_or_else(bad)?;
        // `location[#options]`: no transport option is defined yet, so
        // anything after `#` is an error (docs/ipc-design.md, "Address").
        let (rest, options) = rest.split_once('#').unwrap_or((rest, ""));
        if rest.is_empty() || !options.is_empty() {
            return Err(bad());
        }
        match scheme {
            "us" | "uds" | "unix" => Ok(Address::Unix(PathBuf::from(rest))),
            "uss" | "unix-abstract" => Ok(Address::Abstract(rest.to_owned())),
            "tcp" => {
                let (host, port) = match rest.rsplit_once(':') {
                    Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (
                        h.trim_matches(['[', ']']).to_owned(),
                        p.parse().map_err(|_| bad())?,
                    ),
                    _ => (rest.to_owned(), DEFAULT_PORT),
                };
                Ok(Address::Tcp { host, port })
            }
            _ => Err(bad()),
        }
    }
}

/// Role on a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Role {
    /// Listens for subscribers and publishes every change to them.
    Publisher,
    /// Connects to a publisher and receives its data.
    #[default]
    Subscriber,
}

/// How to join a channel. Parsed from libydb-style flags with
/// [`str::parse`]: `"pub"`, `"sub"`, `"sub:w"`, `"sub,writable,sync-before-read"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectOptions {
    /// Publisher or subscriber.
    pub role: Role,
    /// Subscriber only: send local changes to the publisher (`w`).
    pub writable: bool,
    /// Subscriber only: receive the publisher's data (cleared by `u`).
    pub subscribe: bool,
    /// Subscriber only: call [`Ydb::sync`](crate::Ydb::sync) before every read (`s`).
    pub sync_before_read: bool,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        ConnectOptions {
            role: Role::Subscriber,
            writable: false,
            subscribe: true,
            sync_before_read: false,
        }
    }
}

impl ConnectOptions {
    /// Publisher options.
    pub fn publisher() -> Self {
        ConnectOptions {
            role: Role::Publisher,
            writable: true,
            ..Default::default()
        }
    }
    /// Read-only subscriber options.
    pub fn subscriber() -> Self {
        ConnectOptions::default()
    }
    /// Make a subscriber writable.
    pub fn writable(mut self) -> Self {
        self.writable = true;
        self
    }
}

impl FromStr for ConnectOptions {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self, Error> {
        let mut o = ConnectOptions::default();
        for tok in s.split([',', ':', ' ', '|']).filter(|t| !t.is_empty()) {
            match tok {
                "pub" | "publisher" => {
                    o.role = Role::Publisher;
                    o.writable = true;
                }
                "sub" | "subscriber" => o.role = Role::Subscriber,
                "w" | "writable" => o.writable = true,
                "u" | "unsubscribe" => o.subscribe = false,
                "s" | "sync-before-read" => o.sync_before_read = true,
                _ => return Err(Error::InvalidFlags(format!("{s}: unknown flag `{tok}`"))),
            }
        }
        Ok(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        assert_eq!(
            "uss://ydb".parse::<Address>().unwrap(),
            Address::Abstract("ydb".into())
        );
        assert_eq!(
            "us:///tmp/x".parse::<Address>().unwrap(),
            Address::Unix("/tmp/x".into())
        );
        assert_eq!(
            "tcp://127.0.0.1:9000".parse::<Address>().unwrap(),
            Address::Tcp {
                host: "127.0.0.1".into(),
                port: 9000
            }
        );
        assert_eq!(
            "tcp://h".parse::<Address>().unwrap(),
            Address::Tcp {
                host: "h".into(),
                port: 3677
            }
        );
        assert!("x://y".parse::<Address>().is_err());
        let o: ConnectOptions = "sub:w,s".parse().unwrap();
        assert!(o.writable && o.sync_before_read && o.subscribe && o.role == Role::Subscriber);
        assert_eq!(
            "pub".parse::<ConnectOptions>().unwrap().role,
            Role::Publisher
        );
        assert!("sub,zz".parse::<ConnectOptions>().is_err());
    }

    #[test]
    fn canonical_scheme_names_and_their_aliases_name_the_same_address() {
        assert_eq!(
            "unix-abstract://ydb".parse::<Address>().unwrap(),
            "uss://ydb".parse::<Address>().unwrap()
        );
        for alias in ["unix", "us", "uds"] {
            assert_eq!(
                format!("{alias}:///tmp/x").parse::<Address>().unwrap(),
                Address::Unix("/tmp/x".into())
            );
        }
    }

    #[test]
    fn an_address_with_options_or_without_a_location_is_invalid() {
        // No transport option exists yet, so any option is an error.
        assert!("tcp://h:1#nodelay=1".parse::<Address>().is_err());
        assert!("unix:///tmp/x#mode=0660".parse::<Address>().is_err());
        assert!("unix-abstract://#x=1".parse::<Address>().is_err());
        assert!("unix-abstract://".parse::<Address>().is_err());
        // An empty option list is the same as none.
        assert_eq!(
            "tcp://h:1#".parse::<Address>().unwrap(),
            Address::Tcp {
                host: "h".into(),
                port: 1
            }
        );
    }
}
