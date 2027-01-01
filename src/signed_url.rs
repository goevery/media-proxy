//! Verify native Cloud CDN Signed URLs against the original HTTP request.

use base64::{Engine as _, engine::general_purpose::URL_SAFE};
use hmac::{Hmac, KeyInit, Mac};
use hyper::{Request, header::HOST};
use sha1::Sha1;
use std::collections::HashMap;

const FORWARDED: &str = "x-client-request-url";

pub(crate) struct Verifier {
    host: String,
    keys: HashMap<String, Hmac<Sha1>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Forbidden;

impl Verifier {
    pub(crate) fn new(host: &str, keys: HashMap<String, [u8; 16]>) -> Self {
        // Cloud CDN requires HMAC-SHA1. Prepare each key once, then clone its state per request.
        let keys = keys
            .into_iter()
            .map(|(name, key)| {
                let mac = Hmac::new_from_slice(&key).expect("HMAC accepts 16-byte keys");

                (name, mac)
            })
            .collect();

        Self {
            host: host.to_owned(),
            keys,
        }
    }

    /// Verify the original request at the supplied Unix time in seconds.
    pub(crate) fn verify_at<B>(&self, request: &Request<B>, now: u64) -> Result<(), Forbidden> {
        let query = self.signed_query(request).ok_or(Forbidden)?;

        self.verify_query(request.uri().path(), query, now)
            .ok_or(Forbidden)
    }

    fn signed_query<'a, B>(&self, request: &'a Request<B>) -> Option<&'a str> {
        // h2c carries :authority on the URI. Host, if also present, must agree.
        let uri = request.uri();
        let mut hosts = request.headers().get_all(HOST).iter();
        let host = hosts.next();

        if !uri.path().starts_with('/')
            || (uri.authority().is_none() && host.is_none())
            || uri.authority().is_some_and(|a| a.as_str() != self.host)
            || host.is_some_and(|h| h.as_bytes() != self.host.as_bytes())
            || hosts.next().is_some()
        {
            return None;
        }

        // Cloud CDN can strip the query. The forwarded URL is bearer evidence,
        // not a trusted source of the actual host, path or signing scope.
        let mut forwarded = request.headers().get_all(FORWARDED).iter();
        let Some(value) = forwarded.next() else {
            return uri.query();
        };

        let query = value
            .to_str()
            .ok()?
            .strip_prefix("https://")?
            .strip_prefix(&self.host)?
            .strip_prefix(uri.path())?
            .strip_prefix('?')?;

        if forwarded.next().is_some() || uri.query().is_some_and(|q| q != query) {
            return None;
        }

        Some(query)
    }

    fn verify_query(&self, path: &str, query: &str, now: u64) -> Option<()> {
        // Authenticate the original wire bytes, never a decoded or reordered query.
        let (signed, signature) = query.split_once("&Signature=")?;
        let (prefix, fields) = match signed.strip_prefix("URLPrefix=") {
            Some(policy) => {
                let (prefix, fields) = policy.split_once('&')?;

                (Some(prefix), fields)
            }
            None => (None, signed),
        };

        let (expires, name) = fields.strip_prefix("Expires=")?.split_once("&KeyName=")?;
        if !expires.bytes().all(|b| b.is_ascii_digit()) || expires.parse::<u64>().ok()? <= now {
            return None;
        }

        let mut mac = self.keys.get(name)?.clone();
        if prefix.is_none() {
            mac.update(b"https://");
            mac.update(self.host.as_bytes());
            mac.update(path.as_bytes());
            mac.update(b"?");
        }

        mac.update(signed.as_bytes());

        let mut tag = [0; 20];
        let len = URL_SAFE.decode_slice(signature, &mut tag).ok()?;
        mac.verify_slice(&tag[..len]).ok()?;

        if let Some(prefix) = prefix {
            let scope = URL_SAFE.decode(prefix).ok()?;
            let path_prefix = scope
                .strip_prefix(b"https://")?
                .strip_prefix(self.host.as_bytes())?;

            // An empty path grants the whole host. Otherwise the match starts at '/'.
            if !path.as_bytes().starts_with(path_prefix) {
                return None;
            }
        }

        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::Version;

    // Full URL and prefix test vectors generated independently of the verifier.
    const HOSTNAME: &str = "media.example.com";
    const KEY: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    const PATH: &str = "/photos/dXNlcnMvMTIzLmpwZw/image/width:320,format:webp";
    const FULL: &str = "Expires=1700000000&KeyName=test&Signature=Ga8KrhnNoGG65sMdtCWEg6NJbOo=";
    const PREFIX: &str = "URLPrefix=aHR0cHM6Ly9tZWRpYS5leGFtcGxlLmNvbS9waG90b3MvZFhObGNuTXZNVEl6TG1wd1p3L2ltYWdlLw==&Expires=1700000000&KeyName=test&Signature=q6bGNqih-1fg91TMUel7eimmjlI=";
    const NOW: u64 = 1_699_999_999;

    fn verifier() -> Verifier {
        Verifier::new(
            HOSTNAME,
            [("test".into(), KEY), ("next".into(), [42; 16])].into(),
        )
    }

    fn request(target: &str) -> Request<()> {
        Request::get(target)
            .version(Version::HTTP_2)
            .header(HOST, HOSTNAME)
            .body(())
            .unwrap()
    }

    fn sign(input: &str, key: &[u8; 16]) -> String {
        let mut mac = Hmac::<Sha1>::new_from_slice(key).unwrap();
        mac.update(input.as_bytes());

        URL_SAFE.encode(mac.finalize().into_bytes())
    }

    #[test]
    fn accepts_both_vectors_directly_or_forwarded_only_before_expiration() {
        let verifier = verifier();

        for query in [FULL, PREFIX] {
            let signed = format!("{PATH}?{query}");
            let url = format!("https://{HOSTNAME}{signed}");

            for mut req in [request(&signed), request(PATH)] {
                if req.uri().query().is_some() {
                    assert_eq!(verifier.verify_at(&req, NOW), Ok(()));
                }

                req.headers_mut().insert(FORWARDED, url.parse().unwrap());
                assert_eq!(verifier.verify_at(&req, NOW), Ok(()));

                for now in [NOW + 1, NOW + 2] {
                    assert_eq!(verifier.verify_at(&req, now), Err(Forbidden));
                }
            }
        }
    }

    #[test]
    fn binds_the_signature_to_the_actual_path_and_scope() {
        let verifier = verifier();
        let wider = PATH.replace("320", "640");
        let raw = "/photos/dXNlcnMvMTIzLmpwZw/raw";

        for path in [
            &wider,
            &format!("{PATH},disposition:attachment"),
            &format!("{PATH},filename:YQ"),
        ] {
            let full = request(&format!("{path}?{FULL}"));
            let prefix = request(&format!("{path}?{PREFIX}"));

            assert_eq!(verifier.verify_at(&full, NOW), Err(Forbidden));
            assert_eq!(verifier.verify_at(&prefix, NOW), Ok(()));
        }

        for path in [
            raw,
            &PATH.replace("photos", "other"),
            &PATH.replace("dXNlcnMvMTIzLmpwZw", "YQ"),
        ] {
            for query in [FULL, PREFIX] {
                let req = request(&format!("{path}?{query}"));

                assert_eq!(verifier.verify_at(&req, NOW), Err(Forbidden));
            }
        }
    }

    #[test]
    fn prefixes_require_the_complete_public_origin_but_not_a_trailing_slash() {
        let verifier = verifier();

        for (scope, allowed) in [
            ("https://media.example.com", true),
            ("https://media.example.com/", true),
            ("https://media.example.com/pho", true),
            ("https://media.example.com/photos/users/", false),
            ("https://media.example.co", false),
            ("https://other.example.com/", false),
            ("http://media.example.com/", false),
            ("/photos/", false),
            ("", false),
        ] {
            let fields = format!(
                "URLPrefix={}&Expires=1700000000&KeyName=test",
                URL_SAFE.encode(scope)
            );
            let req = request(&format!(
                "{PATH}?{fields}&Signature={}",
                sign(&fields, &KEY)
            ));

            assert_eq!(verifier.verify_at(&req, NOW).is_ok(), allowed);
        }
    }

    #[test]
    fn requires_the_configured_host_and_rejects_conflicting_or_duplicate_host_headers() {
        let verifier = verifier();
        let signed = format!("{PATH}?{FULL}");
        let target = format!("http://{HOSTNAME}{signed}");
        let mut req = Request::get(&target)
            .version(Version::HTTP_2)
            .body(())
            .unwrap();

        assert_eq!(verifier.verify_at(&req, NOW), Ok(()));

        req.headers_mut().insert(HOST, HOSTNAME.parse().unwrap());
        assert_eq!(verifier.verify_at(&req, NOW), Ok(()));

        req.headers_mut()
            .insert(HOST, "other.test".parse().unwrap());
        assert_eq!(verifier.verify_at(&req, NOW), Err(Forbidden));

        let mut duplicate = request(&signed);
        duplicate
            .headers_mut()
            .append(HOST, HOSTNAME.parse().unwrap());

        for req in [
            duplicate,
            Request::get(&signed).body(()).unwrap(),
            request(&target.replace(HOSTNAME, "other.test")),
            request(&target.replace(HOSTNAME, "media.example.com:443")),
        ] {
            assert_eq!(verifier.verify_at(&req, NOW), Err(Forbidden));
        }
    }

    #[test]
    fn rejects_ambiguous_or_unrelated_forwarded_credentials_even_with_a_valid_query() {
        let verifier = verifier();
        let signed = format!("{PATH}?{FULL}");
        let url = format!("https://{HOSTNAME}{signed}");

        for value in [
            url.replace("https:", "http:"),
            url.replace(HOSTNAME, "other.test"),
            url.replace("320", "640"),
            url.replace(FULL, PREFIX),
            format!("{url}, {url}"),
            String::new(),
        ] {
            let mut req = request(&signed);
            req.headers_mut().insert(FORWARDED, value.parse().unwrap());

            assert_eq!(verifier.verify_at(&req, NOW), Err(Forbidden));
        }

        let mut duplicate = request(PATH);
        duplicate
            .headers_mut()
            .append(FORWARDED, url.parse().unwrap());
        duplicate
            .headers_mut()
            .append(FORWARDED, url.parse().unwrap());

        assert_eq!(verifier.verify_at(&duplicate, NOW), Err(Forbidden));

        // Both paths are covered by the prefix, but the header must still match exactly.
        let mut different = request(&PATH.replace("320", "640"));
        different
            .headers_mut()
            .insert(FORWARDED, url.replace(FULL, PREFIX).parse().unwrap());

        assert_eq!(verifier.verify_at(&different, NOW), Err(Forbidden));
    }

    #[test]
    fn rejects_invalid_authentication_fields_even_when_signed() {
        let verifier = verifier();

        for fields in [
            "KeyName=test&Expires=1700000000",
            "expires=1700000000&KeyName=test",
            "Expires=+1700000000&KeyName=test",
            "Expires=18446744073709551616&KeyName=test",
            "Expires=1700000000&Expires=1700000000&KeyName=test",
            "Expires=1700000000&KeyName=test&KeyName=test",
            "Expires=1700000000&KeyName=test&extra=1",
            "Expires=1700000000&KeyName=unknown",
        ] {
            let input = format!("https://{HOSTNAME}{PATH}?{fields}");
            let req = request(&format!("{PATH}?{fields}&Signature={}", sign(&input, &KEY)));

            assert_eq!(verifier.verify_at(&req, NOW), Err(Forbidden));
        }

        for query in [
            FULL.replace("Signature=G", "Signature=g"),
            FULL.replace("1700000000", "1800000000"),
            FULL.replace("Signature=", "signature="),
            format!("{}%3D", FULL.trim_end_matches('=')),
            FULL.trim_end_matches('=').to_owned(),
            format!("{FULL}&Signature=extra"),
            format!("extra=1&{PREFIX}"),
            format!("{PREFIX}&extra=1"),
            PREFIX.replace("q6bG", "Q6bG"),
        ] {
            let req = request(&format!("{PATH}?{query}"));

            assert_eq!(verifier.verify_at(&req, NOW), Err(Forbidden));
        }
    }

    #[test]
    fn verifies_with_only_the_named_key_during_rotation() {
        let verifier = verifier();
        let target = format!("{PATH}?Expires=1700000000&KeyName=next");
        let input = format!("https://{HOSTNAME}{target}");

        for (key, allowed) in [(KEY, false), ([42; 16], true)] {
            let req = request(&format!("{target}&Signature={}", sign(&input, &key)));

            assert_eq!(verifier.verify_at(&req, NOW).is_ok(), allowed);
        }
    }
}
