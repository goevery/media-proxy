//! A single HTTP byte range, shared by Raw delivery and GCS reads.

use hyper::{HeaderMap, header::RANGE};
use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ByteRange {
    Closed { first: u64, last: u64 },
    From(u64),
    Suffix(u64),
}

impl ByteRange {
    /// Ignore malformed, unsupported and multipart requests. A valid range
    /// can still be unsatisfiable once the object size is known.
    pub(crate) fn parse(headers: &HeaderMap) -> Option<Self> {
        let mut fields = headers.get_all(RANGE).iter();
        let value = fields.next()?.to_str().ok()?.trim();
        let (unit, spec) = value.split_once('=')?;
        if fields.next().is_some() || !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }

        let (first, last) = spec.split_once('-')?;
        match (first, last) {
            ("", count) => Some(Self::Suffix(number(count)?)),
            (first, "") => Some(Self::From(number(first)?)),
            (first, last) => {
                let first = number(first)?;
                let last = number(last)?;

                (first <= last).then_some(Self::Closed { first, last })
            }
        }
    }

    /// Convert inclusive HTTP offsets to a nonempty half-open interval.
    pub(crate) fn resolve(self, size: u64) -> Option<Range<u64>> {
        let bytes = match self {
            Self::Closed { first, last } => first..last.saturating_add(1).min(size),
            Self::From(first) => first..size,
            Self::Suffix(count) => size.saturating_sub(count)..size,
        };

        (!bytes.is_empty()).then_some(bytes)
    }

    pub(crate) fn header(self) -> String {
        match self {
            Self::Closed { first, last } => format!("bytes={first}-{last}"),
            Self::From(first) => format!("bytes={first}-"),
            Self::Suffix(count) => format!("bytes=-{count}"),
        }
    }
}

fn number(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    // HTTP permits arbitrarily long decimal offsets. Values beyond u64 are
    // past every possible object end, not a reason to send the full file.
    Some(value.parse().unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: &str) -> Option<ByteRange> {
        let mut headers = HeaderMap::new();
        headers.insert(RANGE, value.parse().unwrap());

        ByteRange::parse(&headers)
    }

    #[test]
    fn resolves_ranges_without_overflow_or_empty_intervals() {
        for (value, expected) in [
            ("bytes=0-0", Some(0..1)),
            ("BYTES=03-5", Some(3..6)),
            ("bytes=9-", Some(9..10)),
            ("bytes=-3", Some(7..10)),
            ("bytes=-0", None),
            ("bytes=10-", None),
            ("bytes=1-18446744073709551616", Some(1..10)),
            ("bytes=-18446744073709551616", Some(0..10)),
            ("bytes=18446744073709551616-", None),
        ] {
            let range = parse(value).unwrap();
            assert_eq!(range.resolve(10), expected, "{value}");
            assert_eq!(range.resolve(0), None);
        }
    }

    #[test]
    fn ignores_multipart_and_invalid_ranges() {
        for value in [
            "items=0-3",
            "bytes=0-1,3-4",
            "bytes=",
            "bytes=-",
            "bytes=4-1",
            "bytes=+1-",
            "bytes=1 -3",
            "bytes=1--",
        ] {
            assert_eq!(parse(value), None, "{value}");
        }

        let mut headers = HeaderMap::new();
        headers.append(RANGE, "bytes=1-2".parse().unwrap());
        headers.append(RANGE, "bytes=3-4".parse().unwrap());
        assert_eq!(ByteRange::parse(&headers), None);
    }
}
