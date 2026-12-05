use http::header::HeaderValue;
use httpdate::HttpDate;
use std::time::SystemTime;

/// A strong ETag derived from file metadata (size + mtime with nanosecond precision).
///
/// Format is an implementation detail and may change between versions. Clients should
/// treat ETags as opaque values per RFC 9110 §8.8.3.
#[derive(Clone, Debug)]
pub(super) struct ETag(HeaderValue);

impl ETag {
    /// Generate an ETag from file size and modification time.
    ///
    /// Returns `None` only for pre-epoch modification times, which are unsupported.
    pub(super) fn from_metadata(size: u64, modified: SystemTime) -> Option<Self> {
        let duration = modified.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        // NOTE: Changing this format is a cache-busting event for all clients,
        // but is not a semver break (ETags are opaque per RFC 9110 §8.8.3).
        let value = format!(
            "\"{:x}.{:08x}-{:x}\"",
            duration.as_secs(),
            duration.subsec_nanos(),
            size
        );
        HeaderValue::from_str(&value).ok().map(ETag)
    }

    /// Wraps a validator supplied by [`Metadata::etag`](super::backend::Metadata::etag).
    pub(super) fn from_header_value(value: HeaderValue) -> Self {
        ETag(value)
    }

    pub(super) fn into_header_value(self) -> HeaderValue {
        self.0
    }

    /// Strong comparison per RFC 9110 §8.8.3.2: both must not be weak,
    /// and the opaque-tags must be identical.
    fn strong_eq(&self, other: &[u8]) -> bool {
        if other.starts_with(b"W/") {
            return false;
        }
        self.0.as_bytes() == other
    }

    /// Weak comparison per RFC 9110 §8.8.3.2: ignore W/ prefix,
    /// compare opaque-tags.
    fn weak_eq(&self, other: &[u8]) -> bool {
        let this = self.0.as_bytes();
        let other = other.strip_prefix(b"W/").unwrap_or(other);
        let this = this.strip_prefix(b"W/").unwrap_or(this);
        this == other
    }
}

/// Parsed `If-None-Match` header (RFC 9110 §13.1.2).
pub(super) struct IfNoneMatch(HeaderValue);

impl IfNoneMatch {
    pub(super) fn from_header_value(value: &HeaderValue) -> Option<Self> {
        // Reject empty values
        if value.is_empty() {
            return None;
        }
        Some(IfNoneMatch(value.clone()))
    }

    /// Returns true if the precondition passes (none of the ETags match).
    /// A failed precondition (returns false) means we should return 304.
    ///
    /// Uses weak comparison per RFC 9110 §13.1.2. `*` fails whenever a current
    /// representation exists, which is always true here: the caller opened the file.
    /// Without an ETag nothing else can match.
    pub(super) fn precondition_passes(&self, etag: Option<&ETag>) -> bool {
        let bytes = self.0.as_bytes();
        if bytes == b"*" {
            return false;
        }
        etag.map_or(true, |etag| !for_each_etag(bytes, |tag| etag.weak_eq(tag)))
    }
}

/// Parsed `If-Match` header (RFC 9110 §13.1.1).
pub(super) struct IfMatch(HeaderValue);

impl IfMatch {
    pub(super) fn from_header_value(value: &HeaderValue) -> Option<Self> {
        if value.as_bytes().is_empty() {
            return None;
        }
        Some(IfMatch(value.clone()))
    }

    /// Returns true if the precondition passes (at least one ETag matches).
    /// A failed precondition (returns false) means we should return 412.
    ///
    /// Uses strong comparison per RFC 9110 §13.1.1. `*` matches whenever a current
    /// representation exists, which is always true here: the caller opened the file.
    /// Without an ETag nothing else can match.
    pub(super) fn precondition_passes(&self, etag: Option<&ETag>) -> bool {
        let bytes = self.0.as_bytes();
        if bytes == b"*" {
            return true;
        }
        etag.map_or(false, |etag| {
            for_each_etag(bytes, |tag| etag.strong_eq(tag))
        })
    }
}

/// Iterate over comma-separated ETags in a header value, trimming OWS.
/// Returns true if `predicate` returns true for any tag (short-circuits).
///
/// Handles commas inside quoted strings per RFC 9110 §8.8.3 (ETags are quoted).
fn for_each_etag(header: &[u8], mut predicate: impl FnMut(&[u8]) -> bool) -> bool {
    let mut start = 0;
    let mut in_quotes = false;
    for i in 0..header.len() {
        match header[i] {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                let trimmed = trim_ows(&header[start..i]);
                if !trimmed.is_empty() && predicate(trimmed) {
                    return true;
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let trimmed = trim_ows(&header[start..]);
    !trimmed.is_empty() && predicate(trimmed)
}

/// Trim leading/trailing OWS (SP / HTAB) per RFC 9110.
fn trim_ows(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&b| b != b' ' && b != b'\t')
        .map(|i| i + 1)
        .unwrap_or(0);
    if start >= end {
        &[]
    } else {
        &bytes[start..end]
    }
}

pub(super) struct LastModified(pub(super) HttpDate);

impl LastModified {
    /// `None` for times an HTTP-date cannot hold (before 1970, from year 10000 on).
    /// `HttpDate::from` panics on them.
    pub(super) fn from_system_time(time: SystemTime) -> Option<Self> {
        /// 10000-01-01T00:00:00Z in seconds since the epoch.
        const HTTP_DATE_END_SECS: u64 = 253_402_300_800;
        let secs = time.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
        (secs < HTTP_DATE_END_SECS).then(|| LastModified(time.into()))
    }
}

/// The HTTP-date of a header that must carry exactly one date. Several fields or a
/// comma-joined value are a list, not a date, so the header is ignored (RFC 9110 section
/// 13.1.3, 13.1.4).
fn single_http_date(headers: &http::HeaderMap, name: http::header::HeaderName) -> Option<HttpDate> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()?.parse().ok()
}

pub(super) struct IfModifiedSince(HttpDate);

impl IfModifiedSince {
    /// Check if the supplied time means the resource has been modified.
    pub(super) fn is_modified(&self, last_modified: &LastModified) -> bool {
        self.0 < last_modified.0
    }

    /// Read the `If-Modified-Since` field. Ignored (`None`) unless exactly one field is present and
    /// it is a valid HTTP-date (RFC 9110 section 13.1.3).
    pub(super) fn from_headers(headers: &http::HeaderMap) -> Option<IfModifiedSince> {
        single_http_date(headers, http::header::IF_MODIFIED_SINCE).map(IfModifiedSince)
    }
}

pub(super) struct IfUnmodifiedSince(HttpDate);

impl IfUnmodifiedSince {
    /// Check if the supplied time passes the precondtion.
    pub(super) fn precondition_passes(&self, last_modified: &LastModified) -> bool {
        self.0 >= last_modified.0
    }

    /// Read the `If-Unmodified-Since` field. Ignored (`None`) unless exactly one field is present and
    /// it is a valid HTTP-date (RFC 9110 section 13.1.4).
    pub(super) fn from_headers(headers: &http::HeaderMap) -> Option<IfUnmodifiedSince> {
        single_http_date(headers, http::header::IF_UNMODIFIED_SINCE).map(IfUnmodifiedSince)
    }
}

/// Parsed `If-Range` header (RFC 9110 §13.1.5).
///
/// Only a single entity tag that strongly matches the current one holds. An HTTP-date
/// never does: `Last-Modified` has one-second resolution, and the ETag can include a
/// change counter (NTFS ChangeTime) that moves while the date stays the same, so the
/// date is not a strong validator here. Several `If-Range` fields are ambiguous and
/// never hold either. A value that is not an entity tag can never match.
pub(super) struct IfRange(Option<HeaderValue>);

impl IfRange {
    /// Reads the `If-Range` fields of a request; `None` if there is none.
    pub(super) fn from_headers(headers: &http::HeaderMap) -> Option<IfRange> {
        let mut values = headers.get_all(http::header::IF_RANGE).iter();
        let first = values.next()?;
        Some(IfRange(values.next().is_none().then(|| first.clone())))
    }

    /// Returns true if the Range header should be honored.
    pub(super) fn matches(&self, etag: Option<&ETag>) -> bool {
        match (&self.0, etag) {
            (Some(value), Some(etag)) => etag.strong_eq(value.as_bytes()),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: collect all ETags parsed from a header value.
    fn collect_etags(header: &[u8]) -> Vec<Vec<u8>> {
        let mut tags = Vec::new();
        for_each_etag(header, |tag| {
            tags.push(tag.to_vec());
            false // don't short-circuit, collect all
        });
        tags
    }

    #[test]
    fn for_each_etag_simple_list() {
        let tags = collect_etags(b"\"foo\", \"bar\", \"baz\"");
        assert_eq!(
            tags,
            vec![
                b"\"foo\"".to_vec(),
                b"\"bar\"".to_vec(),
                b"\"baz\"".to_vec()
            ]
        );
    }

    #[test]
    fn for_each_etag_comma_inside_quotes() {
        // An ETag containing a comma inside the quoted string should not be split
        let tags = collect_etags(b"\"foo,bar\", \"baz\"");
        assert_eq!(tags, vec![b"\"foo,bar\"".to_vec(), b"\"baz\"".to_vec()]);
    }

    #[test]
    fn for_each_etag_multiple_commas_inside_quotes() {
        let tags = collect_etags(b"\"a,b,c\", \"d\"");
        assert_eq!(tags, vec![b"\"a,b,c\"".to_vec(), b"\"d\"".to_vec()]);
    }

    #[test]
    fn for_each_etag_weak_with_comma_inside() {
        let tags = collect_etags(b"W/\"foo,bar\", \"baz\"");
        assert_eq!(tags, vec![b"W/\"foo,bar\"".to_vec(), b"\"baz\"".to_vec()]);
    }

    #[test]
    fn for_each_etag_single_tag() {
        let tags = collect_etags(b"\"only\"");
        assert_eq!(tags, vec![b"\"only\"".to_vec()]);
    }

    #[test]
    fn for_each_etag_empty() {
        let tags = collect_etags(b"");
        assert!(tags.is_empty());
    }

    #[test]
    fn for_each_etag_whitespace_only() {
        let tags = collect_etags(b"  ,  , ");
        assert!(tags.is_empty());
    }

    #[test]
    fn for_each_etag_short_circuits() {
        let mut count = 0;
        let found = for_each_etag(b"\"a\", \"b\", \"c\"", |_tag| {
            count += 1;
            count == 2 // match on second tag
        });
        assert!(found);
        assert_eq!(count, 2);
    }

    fn etag(value: &'static str) -> ETag {
        ETag::from_header_value(HeaderValue::from_static(value))
    }

    #[test]
    fn last_modified_rejects_unrepresentable_times() {
        use std::time::Duration;
        let epoch = SystemTime::UNIX_EPOCH;
        assert!(LastModified::from_system_time(epoch).is_some());
        assert!(
            LastModified::from_system_time(epoch + Duration::from_secs(253_402_300_799)).is_some()
        );
        assert!(
            LastModified::from_system_time(epoch + Duration::from_secs(253_402_300_800)).is_none()
        );
        assert!(LastModified::from_system_time(epoch - Duration::from_secs(1)).is_none());
    }

    #[test]
    fn if_match_star_passes_without_etag() {
        let star = IfMatch::from_header_value(&HeaderValue::from_static("*")).unwrap();
        assert!(star.precondition_passes(None));
        assert!(star.precondition_passes(Some(&etag("\"a\""))));

        let list = IfMatch::from_header_value(&HeaderValue::from_static("\"a\"")).unwrap();
        assert!(!list.precondition_passes(None));
        assert!(list.precondition_passes(Some(&etag("\"a\""))));
        assert!(!list.precondition_passes(Some(&etag("\"b\""))));
    }

    #[test]
    fn if_none_match_star_fails_without_etag() {
        let star = IfNoneMatch::from_header_value(&HeaderValue::from_static("*")).unwrap();
        assert!(!star.precondition_passes(None));
        assert!(!star.precondition_passes(Some(&etag("\"a\""))));

        let list = IfNoneMatch::from_header_value(&HeaderValue::from_static("\"a\"")).unwrap();
        assert!(list.precondition_passes(None));
        assert!(!list.precondition_passes(Some(&etag("W/\"a\""))));
        assert!(list.precondition_passes(Some(&etag("\"b\""))));
    }

    #[test]
    fn if_range_holds_only_for_one_matching_strong_etag() {
        let mut headers = http::HeaderMap::new();
        assert!(IfRange::from_headers(&headers).is_none());

        let current = etag("\"a\"");
        headers.insert(http::header::IF_RANGE, HeaderValue::from_static("\"a\""));
        let if_range = IfRange::from_headers(&headers).unwrap();
        assert!(if_range.matches(Some(&current)));
        assert!(!if_range.matches(None));
        assert!(!if_range.matches(Some(&etag("\"b\""))));

        headers.insert(http::header::IF_RANGE, HeaderValue::from_static("W/\"a\""));
        assert!(!IfRange::from_headers(&headers)
            .unwrap()
            .matches(Some(&current)));

        // A date never matches, even one equal to the current Last-Modified.
        headers.insert(
            http::header::IF_RANGE,
            HeaderValue::from_static("Sun, 06 Nov 1994 08:49:37 GMT"),
        );
        assert!(!IfRange::from_headers(&headers)
            .unwrap()
            .matches(Some(&current)));

        // Several fields are ambiguous.
        headers.insert(http::header::IF_RANGE, HeaderValue::from_static("\"a\""));
        headers.append(http::header::IF_RANGE, HeaderValue::from_static("\"a\""));
        assert!(!IfRange::from_headers(&headers)
            .unwrap()
            .matches(Some(&current)));
    }
}
