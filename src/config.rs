use crate::signed_url::Verifier;
use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use std::{collections::HashMap, env, net::SocketAddr};

pub(crate) struct Config {
    pub(crate) listen_addr: SocketAddr,
    pub(crate) verifier: Verifier,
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
        let host = get("PUBLIC_HOST").map_err(|_| "PUBLIC_HOST is required and must be UTF-8")?;
        if !valid_host(&host) {
            return Err("PUBLIC_HOST must be a lowercase DNS hostname without a port");
        }
        let keys = get("SIGNING_KEYS").map_err(|_| "SIGNING_KEYS is required and must be UTF-8")?;
        Ok(Self {
            listen_addr,
            verifier: Verifier::new(&host, signing_keys(&keys)?),
        })
    }
}

fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.bytes().any(|b| b.is_ascii_lowercase()))
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn signing_keys(value: &str) -> Result<HashMap<String, [u8; 16]>, &'static str> {
    let mut keys = HashMap::new();
    for entry in value.split(',') {
        if keys.len() == 3 {
            return Err("SIGNING_KEYS supports at most three keys");
        }
        let (name, encoded) = entry
            .split_once(':')
            .ok_or("SIGNING_KEYS requires name:key pairs")?;
        if !(1..=63).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("SIGNING_KEYS contains an invalid key name");
        }
        let mut key = [0; 16];
        if URL_SAFE.decode_slice(encoded, &mut key) != Ok(key.len()) {
            return Err("SIGNING_KEYS requires 16-byte keys in padded Base64URL");
        }
        if keys.insert(name.to_owned(), key).is_some() {
            return Err("SIGNING_KEYS contains a duplicate key name");
        }
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "test:AAECAwQFBgcICQoLDA0ODw==";

    fn load(
        addr: Option<&str>,
        host: Option<&str>,
        keys: Option<&str>,
    ) -> Result<Config, &'static str> {
        Config::load(|name| {
            match name {
                "LISTEN_ADDR" => addr,
                "PUBLIC_HOST" => host,
                "SIGNING_KEYS" => keys,
                _ => None,
            }
            .map(str::to_owned)
            .ok_or(env::VarError::NotPresent)
        })
    }

    #[test]
    fn defaults_to_loopback_and_accepts_a_configured_address() {
        let config = load(None, Some("media.example.com"), Some(KEY)).unwrap();
        assert_eq!(config.listen_addr, "127.0.0.1:8787".parse().unwrap());
        let config = load(Some("[::1]:9000"), Some("media-1.example.com"), Some(KEY)).unwrap();
        assert_eq!(config.listen_addr, "[::1]:9000".parse().unwrap());
    }

    #[test]
    fn rejects_invalid_addresses_instead_of_using_the_default() {
        for value in ["", "localhost:8787", "127.0.0.1", "127.0.0.1:65536"] {
            assert!(
                load(Some(value), Some("media.example.com"), Some(KEY)).is_err(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn requires_one_public_hostname() {
        assert!(load(None, None, Some(KEY)).is_err());
        for host in [
            "",
            "localhost",
            "127.0.0.1",
            "https://a.test",
            "a.test:443",
            "a.test/",
            "a.test.",
            "A.test",
            "*.test",
            "a..test",
            "-a.test",
            "a-.test",
            "a@b.test",
            &format!("{}.test", "a".repeat(64)),
            &"ab.".repeat(85)[..254],
        ] {
            assert!(load(None, Some(host), Some(KEY)).is_err(), "{host}");
        }
    }

    #[test]
    fn requires_one_to_three_unique_named_cloud_cdn_keys() {
        let three = format!(
            "{KEY},A_b-2:_____________________w==,{}:AAAAAAAAAAAAAAAAAAAAAA==",
            "x".repeat(63)
        );
        let keys = signing_keys(&three).unwrap();
        assert_eq!(keys.len(), 3);
        assert_eq!(keys["A_b-2"], [255; 16]);
        assert!(load(None, Some("media.example.com"), None).is_err());
        for value in [
            "",
            "test",
            "test:",
            "test:YWJj",
            "test:AAECAwQFBgcICQoLDA0ODw",
            "test:AAECAwQFBgcICQoLDA0ODx==",
            "test:AAECAwQFBgcICQoLDA0ODxA=",
            &KEY.replace("test", ""),
            &KEY.replace("test", "not.valid"),
            &KEY.replace("test", &"x".repeat(64)),
            &format!("{KEY},"),
            &format!("{KEY},{KEY}"),
            &format!("{three},other:AAAAAAAAAAAAAAAAAAAAAA=="),
        ] {
            assert!(signing_keys(value).is_err());
        }
    }
}
