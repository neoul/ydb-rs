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
