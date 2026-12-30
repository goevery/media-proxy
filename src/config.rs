use crate::delivery::valid_alias;
use crate::signed_url::Verifier;
use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use std::{
    collections::HashMap,
    env,
    net::{Ipv4Addr, SocketAddr},
};

pub(crate) struct Config {
    pub(crate) listen_addr: SocketAddr,
    pub(crate) verifier: Verifier,
    pub(crate) buckets: HashMap<String, String>,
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
        let verifier = Verifier::new(&host, signing_keys(&keys)?);

        let aliases =
            get("BUCKET_ALIASES").map_err(|_| "BUCKET_ALIASES is required and must be UTF-8")?;
        let buckets = bucket_aliases(&aliases)?;

        Ok(Self {
            listen_addr,
            verifier,
            buckets,
        })
    }
}

fn bucket_aliases(value: &str) -> Result<HashMap<String, String>, &'static str> {
    let mut buckets = HashMap::new();

    for entry in value.split(',') {
        let (alias, bucket) = entry
            .split_once(':')
            .ok_or("BUCKET_ALIASES requires alias:bucket pairs")?;

        if !valid_alias(alias) {
            return Err("BUCKET_ALIASES contains an invalid alias");
        }

        if !valid_bucket_name(bucket) {
            return Err("BUCKET_ALIASES contains an invalid GCS bucket name");
        }

        if buckets
            .insert(alias.to_owned(), bucket.to_owned())
            .is_some()
        {
            return Err("BUCKET_ALIASES contains a duplicate alias");
        }
    }

    Ok(buckets)
}

// Validate GCS naming syntax locally, without checking existence or permissions.
fn valid_bucket_name(name: &str) -> bool {
    (3..=222).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
        && name.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && part.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                })
        })
        && name.parse::<Ipv4Addr>().is_err()
        && !name.starts_with("goog")
        && !["google", "g00gle", "go0gle", "g0ogle"]
            .iter()
            .any(|word| name.contains(word))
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
                "BUCKET_ALIASES" => Some("photos:private-media,docs:private-docs"),
                _ => None,
            }
            .map(str::to_owned)
            .ok_or(env::VarError::NotPresent)
        })
    }

    #[test]
    fn defaults_to_loopback_and_accepts_a_configured_address() {
        let default = load(None, Some("media.example.com"), Some(KEY)).unwrap();
        let custom = load(Some("[::1]:9000"), Some("media-1.example.com"), Some(KEY)).unwrap();

        assert_eq!(default.listen_addr, "127.0.0.1:8787".parse().unwrap());
        assert_eq!(custom.listen_addr, "[::1]:9000".parse().unwrap());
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
    fn requires_explicit_alias_mappings_and_never_falls_back_to_bucket_names() {
        let missing = Config::load(|name| match name {
            "PUBLIC_HOST" => Ok("media.example.com".into()),
            "SIGNING_KEYS" => Ok(KEY.into()),
            _ => Err(env::VarError::NotPresent),
        });

        assert_eq!(
            missing.err(),
            Some("BUCKET_ALIASES is required and must be UTF-8")
        );

        let config = load(None, Some("media.example.com"), Some(KEY)).unwrap();

        assert_eq!(config.buckets["photos"], "private-media");
        assert_eq!(config.buckets["docs"], "private-docs");
        assert!(!config.buckets.contains_key("private-media"));
    }

    #[test]
    fn rejects_malformed_or_duplicate_mappings_without_echoing_private_values() {
        for value in [
            "",
            "photos",
            "photos:",
            ":private-media",
            "Photos:private-media",
            "1:private-media",
            "photos:gs://private-media",
            "photos:private-media/folder",
            "photos:private-media:extra",
            "photos:private-media,",
            "photos:private-media, docs:private-docs",
            "photos:private-media,photos:private-media",
            "photos:private-media,photos:another-bucket",
        ] {
            let error = bucket_aliases(value).unwrap_err();

            assert!(!error.contains("private-media"));
        }
    }

    #[test]
    fn validates_gcs_bucket_names_separately_from_aliases() {
        let longest = ("a".repeat(63) + ".").repeat(3) + &"b".repeat(30);

        for name in [
            "abc",
            "1-a_b",
            "media.example.com",
            &"x".repeat(63),
            &longest,
        ] {
            assert!(valid_bucket_name(name));
        }

        for name in [
            "ab",
            "Bad",
            "-abc",
            "abc_",
            "a..b",
            "a b",
            "192.168.0.1",
            "goog-data",
            "my-google-data",
            "a-g00gle-b",
            &"x".repeat(64),
            &format!("{longest}x"),
        ] {
            assert!(!valid_bucket_name(name));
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
