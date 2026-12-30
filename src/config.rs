use std::{env, net::SocketAddr};

pub(crate) struct Config {
    pub(crate) listen_addr: SocketAddr,
}

impl Config {
    pub(crate) fn from_env() -> Result<Self, &'static str> {
        Self::load(env::var)
    }

    fn load(
        get: impl Fn(&'static str) -> Result<String, env::VarError>,
    ) -> Result<Self, &'static str> {
        let listen_addr = match get("LISTEN_ADDR") {
            Ok(value) => value
                .parse()
                .map_err(|_| "LISTEN_ADDR must be an IP address and port")?,
            Err(env::VarError::NotPresent) => SocketAddr::from(([127, 0, 0, 1], 8787)),
            Err(env::VarError::NotUnicode(_)) => return Err("LISTEN_ADDR must be valid UTF-8"),
        };
        Ok(Self { listen_addr })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_loopback_when_unset() {
        let config = Config::load(|_| Err(env::VarError::NotPresent)).unwrap();
        assert_eq!(config.listen_addr, "127.0.0.1:8787".parse().unwrap());
    }

    #[test]
    fn uses_the_configured_listen_address() {
        let config = Config::load(|name| match name {
            "LISTEN_ADDR" => Ok("[::1]:9000".into()),
            _ => Err(env::VarError::NotPresent),
        })
        .unwrap();
        assert_eq!(config.listen_addr, "[::1]:9000".parse().unwrap());
    }

    #[test]
    fn rejects_invalid_addresses_instead_of_using_the_default() {
        for value in ["", "localhost:8787", "127.0.0.1", "127.0.0.1:65536"] {
            assert!(Config::load(|_| Ok(value.into())).is_err(), "{value:?}");
        }
    }
}
