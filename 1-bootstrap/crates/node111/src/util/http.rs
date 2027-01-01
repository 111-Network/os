//! HTTPS fetching (ureq + rustls + webpki-roots — no native cert store dependency,
//! deterministic on musl). Used by installer, updater, and prefetch steps.
//!
//! Production callers pass **https** first-party endpoints only (GitHub Releases +
//! the own-domain mirror, per spec v2.1 "Security & trust model"). The scheme rule
//! is enforced here ([`check_url`], Layer 7 §9.5 T6):
//!
//! - `https://` passes, and a redirect may only go to another `https://` URL;
//! - `http://` to a loopback IP literal (`127.0.0.0/8`, `[::1]`) passes: the
//!   installer's own `/health` check of the local daemon and the loopback fixture
//!   servers of the tests; those bytes never leave the host;
//! - any other `http://` URL passes **only** as a typed [`HttpException`]: the home
//!   hub's LAN `origin_base` learned at enrolment, or a URL the user typed for
//!   `111 update --from` or for a dataset. Every byte fetched that way still passes
//!   minisign, the floor, the pins and the tree check (the updater), or a signed
//!   entry's block hashes and sha256 (a dataset); the transport is never trusted;
//! - every other scheme is refused, and no `http://` request follows a redirect.
//!
//! [`Fetcher::get`] reads one body into memory. [`Fetcher::get_to_file`] streams one
//! bounded range of a dataset into a file (Layer 8 §7.3).

use anyhow::Context;
use std::fs::File;
use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::FileExt;
use std::time::Duration;

/// Bytes read per write when a body is streamed into a file.
const CHUNK: usize = 64 * 1024;

/// The slowest source that still serves a range, bytes per second: it bounds the body
/// of a [`Fetcher::get_to_file`] call (Layer 8 §7.3 (1)).
const FLOOR_RATE: u64 = 64 * 1024;

/// The least time a range's body gets: at the floor rate alone the last block of a
/// file or a small sidecar would have milliseconds, less than one lost packet costs.
const MIN_BODY_TIME: Duration = Duration::from_secs(10);

/// The three typed exceptions under which an `http://` URL to a non-loopback host
/// passes the fetcher (Layer 7 §9.5 T6; Layer 8 §7.3 (2)). Nothing else may pass one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpException {
    /// The home hub's LAN `origin_base`, `http://<hub host>:11180/origin/v1/`
    /// (Layer 7 §9.1, S4).
    HomeHubOrigin,
    /// A URL the user typed for `111 update --from <url>` (Layer 7 §9.2).
    UserTypedFrom,
    /// A URL the user typed for a dataset: a first copy's upstream, a source, or
    /// `111 dataset import --from <url>` (Layer 8 §7.3 (2)).
    UserTypedDataset,
}

/// Why a URL was refused before any request was made (§9.5 T6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlRefused {
    /// `http://` to a host that is not a loopback IP literal, without a typed
    /// [`HttpException`].
    PlainHttp { url: String },
    /// Neither `https://` nor `http://`.
    Scheme { url: String },
}

impl std::fmt::Display for UrlRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UrlRefused::PlainHttp { url } => write!(
                f,
                "refusing plain http:// to a non-loopback host ({url}): only the home hub's \
                 origin and a URL typed for `111 update --from` or for a dataset may use http://"
            ),
            UrlRefused::Scheme { url } => {
                write!(
                    f,
                    "refusing a URL that is neither https:// nor http:// ({url})"
                )
            }
        }
    }
}

impl std::error::Error for UrlRefused {}

/// The scheme of a URL that passed [`check_url`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Https,
    Http,
}

/// The §9.5 T6 rule: `https://` passes; `http://` passes to a loopback IP literal,
/// or to any host under a typed `exception`; everything else is refused. The scheme
/// is matched case-insensitively (RFC 3986 §3.1).
pub fn check_url(url: &str, exception: Option<HttpException>) -> Result<Scheme, UrlRefused> {
    if strip_prefix_ci(url, "https://").is_some() {
        return Ok(Scheme::Https);
    }
    let Some(rest) = strip_prefix_ci(url, "http://") else {
        return Err(UrlRefused::Scheme {
            url: url.to_string(),
        });
    };
    if exception.is_some() || authority_is_loopback(rest) {
        Ok(Scheme::Http)
    } else {
        Err(UrlRefused::PlainHttp {
            url: url.to_string(),
        })
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// Whether the authority at the start of `rest` (what follows `http://`) names a
/// loopback IP literal. Fails closed: userinfo (`@`), host names (`localhost`
/// included: a resolver decides where it points) and anything unparsable are not
/// loopback.
fn authority_is_loopback(rest: &str) -> bool {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return false;
    }
    if let Some(v6) = authority.strip_prefix('[') {
        let Some((host, after)) = v6.split_once(']') else {
            return false;
        };
        let port_ok = after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        return port_ok && host.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }
    let host = match authority.split_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return false,
        None => authority,
    };
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// The bytes one [`Fetcher::get_to_file`] call asks of a source: `len` from `first`.
#[derive(Debug, Clone, Copy)]
pub struct ByteRange<'a> {
    pub first: u64,
    pub len: u64,
    /// The [`Ranged::validator`] the first part came with, sent as `If-Range`. A source
    /// may ignore it, so the answer's own is held to it too: another version is
    /// [`RangeError::CannotResume`]. A part that names no version passes; its
    /// [`Ranged::total`] is then all the caller has to compare before the hash.
    pub if_range: Option<&'a str>,
}

/// What a [`Fetcher::get_to_file`] call wrote, and what the source says of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranged {
    /// Bytes written: the whole range, or fewer where the source's file ends in it.
    pub len: u64,
    /// The file's size as the source states it: a claim, never a size to trust.
    pub total: u64,
    /// The source's strong `ETag`, else its `Last-Modified`.
    pub validator: Option<String>,
}

/// Why a [`Fetcher::get_to_file`] call failed. The caller knows the URL.
#[derive(Debug)]
pub enum RangeError {
    /// The scheme rule (§9.5 T6), before any request.
    Refused(UrlRefused),
    /// The caller's own range: empty, past what a file can hold, or longer than the
    /// fetcher's cap. No request was made.
    BadRange,
    /// The whole file answered for a range past its start, or the answer is not of the
    /// version [`ByteRange::if_range`] names: the source has no ranges, or another
    /// file by now. Nothing was written (Layer 8 §7.3 (1)).
    CannotResume,
    /// Any answer but 200 and 206, 503 among them. Nothing was written.
    Status(u16),
    /// An answer that does not carry the range asked, or lies about its length.
    BadAnswer(&'static str),
    /// The body did not arrive within its bound, stalled or below the floor rate.
    Stalled,
    /// No answer, or a connection lost inside the body.
    Transport(ureq::Error),
    /// The local file did not take the bytes.
    File(std::io::Error),
}

impl std::fmt::Display for RangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RangeError::Refused(e) => e.fmt(f),
            RangeError::BadRange => f.write_str("a range no request can ask for"),
            RangeError::CannotResume => f.write_str(
                "the source cannot resume: it has no ranges, or another version of the file",
            ),
            RangeError::Status(code) => write!(f, "the source answered {code}"),
            RangeError::BadAnswer(why) => write!(f, "the source's answer is refused: {why}"),
            RangeError::Stalled => f.write_str("the source stalled or is too slow"),
            RangeError::Transport(e) => write!(f, "no answer from the source: {e}"),
            RangeError::File(e) => write!(f, "writing the bytes: {e}"),
        }
    }
}

impl std::error::Error for RangeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RangeError::Refused(e) => Some(e),
            RangeError::Transport(e) => Some(e),
            RangeError::File(e) => Some(e),
            _ => None,
        }
    }
}

/// `Content-Range: bytes first-last/total`, each a plain numeral, `first <= last <
/// total`. `None` for anything else, an unknown total (`*`) among it.
fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let num = |s: &str| {
        let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| s.parse::<u64>().ok()).flatten()
    };
    let (range, total) = strip_prefix_ci(value, "bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let (first, last, total) = (num(first)?, num(last)?, num(total)?);
    (first <= last && last < total).then_some((first, last, total))
}

/// The validator an answer carries for a later `If-Range` (RFC 9110 §13.1.5): a weak
/// tag cannot be one. At most 256 bytes: it goes back out in a header.
fn validator_of(headers: &ureq::http::HeaderMap) -> Option<String> {
    let said = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let strong = |t: &&str| t.len() >= 2 && t.starts_with('"') && t.ends_with('"');
    said("etag")
        .filter(strong)
        .or_else(|| said("last-modified"))
        .filter(|v| v.len() <= 256)
        .map(str::to_owned)
}

/// Whether an answer is of the version `asked` names, a [`Ranged::validator`]: judged on
/// the header that one came from, byte for byte, so a weak tag never is. `None` where
/// the answer lacks that header.
fn same_version(headers: &ureq::http::HeaderMap, asked: &str) -> Option<bool> {
    let tag = asked.starts_with('"');
    let said = headers.get(if tag { "etag" } else { "last-modified" })?;
    Some(said.as_bytes() == asked.as_bytes())
}

pub struct Fetcher {
    agent: ureq::Agent,
    timeout: Duration,
    min_body_time: Duration,
    max_bytes: u64,
    http_exception: Option<HttpException>,
}

impl Fetcher {
    /// `timeout` bounds connect AND the whole call; bodies are capped at `max_bytes`
    /// (a larger body is a hard error, not a truncation). No [`HttpException`]:
    /// `http://` passes only to a loopback IP literal.
    pub fn new(timeout: Duration, max_bytes: u64) -> anyhow::Result<Self> {
        Self::built(timeout, timeout, ureq::Proxy::try_from_env(), max_bytes)
    }

    /// [`Fetcher::new`] for a host on the LAN: it is asked straight, past any proxy the
    /// environment names, and has `connect` of the `timeout` to take the connection.
    pub fn for_lan(connect: Duration, timeout: Duration, max_bytes: u64) -> anyhow::Result<Self> {
        Self::built(connect, timeout, None, max_bytes)
    }

    fn built(
        connect: Duration,
        timeout: Duration,
        proxy: Option<ureq::Proxy>,
        max_bytes: u64,
    ) -> anyhow::Result<Self> {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::WebPki)
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .proxy(proxy)
            .timeout_connect(Some(connect))
            .timeout_global(Some(timeout))
            .build();
        Ok(Fetcher {
            agent: ureq::Agent::new_with_config(config),
            timeout,
            min_body_time: MIN_BODY_TIME,
            max_bytes,
            http_exception: None,
        })
    }

    /// This fetcher with the typed `http://` exception (§9.5 T6): the updater builds
    /// one per home-hub or `--from <url>` origin, never for an internet base.
    pub fn allowing_http(mut self, exception: HttpException) -> Self {
        self.http_exception = Some(exception);
        self
    }

    /// The typed exception this fetcher carries, if any.
    pub fn http_exception(&self) -> Option<HttpException> {
        self.http_exception
    }

    /// The scheme rule (§9.5 T6) before any request: an `https://` request then
    /// follows redirects to `https://` only; an `http://` request follows none
    /// (a 3xx answer is an error).
    fn checked(&self, url: &str) -> anyhow::Result<Scheme> {
        Ok(check_url(url, self.http_exception)?)
    }

    /// GET `url`, return body (capped). Errors carry the URL.
    pub fn get(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        self.get_capped(url, self.max_bytes)
    }

    /// [`Fetcher::get`] with a tighter body cap (`max_bytes`, never above the
    /// fetcher's own): a manifest is read at most at its parse limit.
    pub fn get_capped(&self, url: &str, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
        let cap = max_bytes.min(self.max_bytes);
        let scheme = self.checked(url)?;
        let req = self.agent.get(url).config();
        let req = match scheme {
            Scheme::Https => req.https_only(true),
            Scheme::Http => req.max_redirects(0),
        }
        .build();
        let mut resp = req.call().with_context(|| format!("GET {url}"))?;
        anyhow::ensure!(
            !resp.status().is_redirection(),
            "GET {url}: refusing to follow a redirect from plain http:// ({})",
            resp.status()
        );
        let body = resp
            .body_mut()
            .with_config()
            // ureq's limit refuses a read once `limit` bytes are in, EOF included,
            // so a body of exactly `cap` bytes needs one byte of room.
            .limit(cap.saturating_add(1))
            .read_to_vec()
            .with_context(|| format!("GET {url}: reading body (cap {cap} bytes)"))?;
        anyhow::ensure!(
            body.len() as u64 <= cap,
            "GET {url}: body exceeds the cap of {cap} bytes"
        );
        Ok(body)
    }

    /// The bound on the body of a range of `len` bytes: `len` at [`FLOOR_RATE`]
    /// (256 s for 16 MiB, 64 s for 4 MiB), never below [`MIN_BODY_TIME`]. ureq has no
    /// timeout per read; on a one-range call the whole body's is the stall bound.
    fn body_time(&self, len: u64) -> Duration {
        Duration::from_millis(len.saturating_mul(1000) / FLOOR_RATE).max(self.min_body_time)
    }

    /// GET one byte range of `url` into `file` at `offset` (Layer 8 §7.3 (1)): one
    /// request, streamed in [`CHUNK`]-sized reads, never retried here. The scheme
    /// rule and the cap are [`Fetcher::get`]'s; the fetcher's `timeout` bounds the
    /// answer's head, [`Fetcher::body_time`] its body, the two together the call.
    ///
    /// A `206` must name exactly the range asked, cut at the end of the source's file.
    /// A `200` is the whole file: refused past the file's start, else read as far as
    /// the range goes. Either must be of the version [`ByteRange::if_range`] names. An
    /// answer that fails a rule writes nothing; a call that fails inside the body
    /// leaves bytes in the range's place and nowhere else.
    pub fn get_to_file(
        &self,
        url: &str,
        range: ByteRange<'_>,
        file: &File,
        offset: u64,
    ) -> Result<Ranged, RangeError> {
        let ByteRange { first, len, .. } = range;
        let capped = (1..=self.max_bytes).contains(&len);
        let in_file = offset.checked_add(len).map(i64::try_from);
        let (Some(end), Some(Ok(_)), true) = (first.checked_add(len), in_file, capped) else {
            return Err(RangeError::BadRange);
        };
        let scheme = check_url(url, self.http_exception).map_err(RangeError::Refused)?;
        let mut req = self.agent.get(url);
        req = req.header("Range", format!("bytes={first}-{}", end - 1));
        // bytes of the file itself: a coded body has other offsets
        req = req.header("Accept-Encoding", "identity");
        if let Some(v) = range.if_range {
            req = req.header("If-Range", v);
        }
        let body_time = self.body_time(len);
        let req = req
            .config()
            .http_status_as_error(false)
            .timeout_recv_response(Some(self.timeout))
            .timeout_recv_body(Some(body_time))
            .timeout_global(Some(self.timeout.saturating_add(body_time)));
        let req = match scheme {
            Scheme::Https => req.https_only(true),
            Scheme::Http => req.max_redirects(0),
        }
        .build();
        let mut resp = req.call().map_err(RangeError::Transport)?;

        let said = |name| resp.headers().get(name).and_then(|v| v.to_str().ok());
        let length = resp.body().content_length();
        let status = resp.status().as_u16();
        let (want, total) = match status {
            206 => {
                let named = said("content-range").and_then(content_range);
                let (a, b, total) = named.ok_or(RangeError::BadAnswer("no range named"))?;
                if a != first || b != (end - 1).min(total - 1) {
                    return Err(RangeError::BadAnswer("another range than the one asked"));
                }
                let want = b - a + 1;
                if length.is_some_and(|l| l != want) {
                    return Err(RangeError::BadAnswer("a length that is not its range's"));
                }
                (want, total)
            }
            200 if first > 0 => return Err(RangeError::CannotResume),
            200 => {
                let total = length.ok_or(RangeError::BadAnswer("no length named"))?;
                (total.min(len), total)
            }
            other => return Err(RangeError::Status(other)),
        };
        // A part may leave out the version it was asked for (RFC 9110 §15.3.7); a whole
        // file is the answer to another version, unless it names this one.
        let same = range.if_range.map(|v| same_version(resp.headers(), v));
        if same.is_some_and(|s| !s.unwrap_or(status == 206)) {
            return Err(RangeError::CannotResume);
        }
        let coding = resp.headers().get("content-encoding");
        if coding.is_some_and(|c| !c.as_bytes().eq_ignore_ascii_case(b"identity")) {
            return Err(RangeError::BadAnswer("a coded body"));
        }
        let validator = validator_of(resp.headers());

        let mut body = resp.body_mut().as_reader();
        let mut buf = vec![0u8; usize::try_from(want).map_or(CHUNK, |w| w.min(CHUNK))];
        let mut done = 0;
        while done < want {
            let room = usize::try_from(want - done).map_or(buf.len(), |w| w.min(buf.len()));
            let n = match body.read(&mut buf[..room]).map_err(ureq::Error::from) {
                Ok(0) => return Err(RangeError::BadAnswer("a body shorter than its range")),
                Ok(n) => n,
                Err(ureq::Error::Timeout(_)) => return Err(RangeError::Stalled),
                Err(e) => return Err(RangeError::Transport(e)),
            };
            file.write_all_at(&buf[..n], offset + done)
                .map_err(RangeError::File)?;
            done += n as u64;
        }
        // Read to the body's end, so the connection serves the next range; a `200` that
        // goes on past the range is cut here, with its connection.
        if (status == 206 || want == total) && matches!(body.read(&mut [0]), Ok(1..)) {
            return Err(RangeError::BadAnswer("a body longer than its range"));
        }
        Ok(Ranged {
            len: done,
            total,
            validator,
        })
    }

    /// HEAD `url`, returning the HTTP Date header value when present (clock sanity).
    pub fn head_date(&self, url: &str) -> anyhow::Result<Option<String>> {
        let scheme = self.checked(url)?;
        let req = self.agent.head(url).config();
        let req = match scheme {
            Scheme::Https => req.https_only(true),
            Scheme::Http => req.max_redirects(0),
        }
        .build();
        let resp = req.call().with_context(|| format!("HEAD {url}"))?;
        Ok(resp
            .headers()
            .get("date")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned))
    }
}

/// Whether `err` (from [`Fetcher::get`]) is an HTTP 404 answer: the updater tries
/// the next origin on one (Layer 7 §9.3, G12).
pub fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|e| {
        matches!(
            e.downcast_ref::<ureq::Error>(),
            Some(ureq::Error::StatusCode(404))
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXCEPTIONS: [HttpException; 3] = [
        HttpException::HomeHubOrigin,
        HttpException::UserTypedFrom,
        HttpException::UserTypedDataset,
    ];

    #[test]
    fn https_always_passes() {
        for url in [
            "https://install.111.network/stable/channel-111-stable.toml",
            "HTTPS://github.com/x",
            "https://10.0.0.1/x",
        ] {
            assert_eq!(check_url(url, None), Ok(Scheme::Https), "{url}");
        }
    }

    #[test]
    fn loopback_http_passes_without_an_exception() {
        for url in [
            "http://127.0.0.1:11180/health",
            "http://127.0.0.1",
            "http://127.1.2.3:9/x?y",
            "http://[::1]:11180/",
            "http://[::1]",
            "HTTP://127.0.0.1:1/",
        ] {
            assert_eq!(check_url(url, None), Ok(Scheme::Http), "{url}");
        }
    }

    #[test]
    fn other_http_needs_a_typed_exception() {
        for url in [
            "http://192.168.1.10:11180/origin/v1/",
            "http://10.0.0.7/",
            "http://example.com/x",
            "http://localhost:11180/",
            "http://user@127.0.0.1:1/",
            "http://127.0.0.1@evil.example/",
            "http://127.0.0.1:port/",
            "http://127.0.0.1:/",
            "http://[::1/",
            "http://[::1]x/",
            "http://[fd00::1]:11180/",
            "http://",
        ] {
            assert_eq!(
                check_url(url, None),
                Err(UrlRefused::PlainHttp { url: url.into() }),
                "{url}"
            );
            for e in EXCEPTIONS {
                assert_eq!(check_url(url, Some(e)), Ok(Scheme::Http), "{url} {e:?}");
            }
        }
    }

    #[test]
    fn other_schemes_are_refused_even_under_an_exception() {
        for url in ["file:///etc/passwd", "ftp://x/", "/media/stick", "", "htt"] {
            for e in EXCEPTIONS.map(Some).into_iter().chain([None]) {
                assert_eq!(
                    check_url(url, e),
                    Err(UrlRefused::Scheme { url: url.into() }),
                    "{url}"
                );
            }
        }
    }

    #[test]
    fn the_fetcher_refuses_before_any_request() {
        let f = Fetcher::new(Duration::from_secs(1), 1024).unwrap();
        assert_eq!(f.http_exception(), None);
        let err = f.get("http://192.0.2.1:9/x").unwrap_err();
        assert!(err.downcast_ref::<UrlRefused>().is_some(), "{err:#}");
        let err = f.head_date("http://192.0.2.1:9/x").unwrap_err();
        assert!(err.downcast_ref::<UrlRefused>().is_some(), "{err:#}");
        let f = f.allowing_http(HttpException::HomeHubOrigin);
        assert_eq!(f.http_exception(), Some(HttpException::HomeHubOrigin));
        assert!(f.get("file:///etc/passwd").is_err());
    }

    /// A plain-http answer that redirects is an error, never followed.
    #[test]
    fn http_redirects_are_not_followed() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = conn.read(&mut buf);
            let _ = conn.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://192.0.2.1/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let f = Fetcher::new(Duration::from_secs(5), 1024).unwrap();
        let err = f.get(&format!("http://127.0.0.1:{port}/x")).unwrap_err();
        assert!(format!("{err:#}").contains("redirect"), "{err:#}");
        server.join().unwrap();
    }

    /// A body of exactly the cap passes; one byte more is an error.
    #[test]
    fn the_cap_is_inclusive() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = conn.read(&mut buf);
                let _ = conn.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd",
                );
            }
        });
        let f = Fetcher::new(Duration::from_secs(5), 1024).unwrap();
        let url = format!("http://127.0.0.1:{port}/x");
        assert_eq!(f.get_capped(&url, 4).unwrap(), b"abcd");
        assert!(f.get_capped(&url, 3).is_err());
        server.join().unwrap();
    }

    #[test]
    fn not_found_is_recognised() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = conn.read(&mut buf);
            let _ = conn.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let f = Fetcher::new(Duration::from_secs(5), 1024).unwrap();
        let err = f.get(&format!("http://127.0.0.1:{port}/x")).unwrap_err();
        assert!(is_not_found(&err), "{err:#}");
        server.join().unwrap();
        let refused = f.get("http://192.0.2.1/x").unwrap_err();
        assert!(!is_not_found(&refused));
    }

    // ------------------------------------------------ get_to_file (Layer 8 §7.3)

    /// What a source does after the bytes of an answer.
    #[derive(Clone, Copy, PartialEq)]
    enum Then {
        /// Reads the next request on the same connection.
        Stay,
        Close,
        /// Holds the connection open and sends nothing more.
        Stall,
        /// Sends one byte every 20 ms for as long as the peer takes them.
        Drip,
    }

    /// A source on a loopback port: one entry of `conns` per connection, each a list of
    /// answers. Its handle gives the heads of the requests it read, per connection.
    fn source(
        conns: Vec<Vec<(Vec<u8>, Then)>>,
    ) -> (String, std::thread::JoinHandle<Vec<Vec<String>>>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        let served = std::thread::spawn(move || {
            let mut heads = Vec::new();
            for answers in conns {
                let (mut conn, _) = listener.accept().unwrap();
                let mut seen = Vec::new();
                for (bytes, then) in answers {
                    let mut head = Vec::new();
                    let mut byte = [0u8];
                    while !head.ends_with(b"\r\n\r\n") && conn.read(&mut byte).unwrap_or(0) == 1 {
                        head.push(byte[0]);
                    }
                    seen.push(String::from_utf8(head).unwrap().to_ascii_lowercase());
                    let _ = conn.write_all(&bytes);
                    match then {
                        Then::Stay => {}
                        Then::Close => break,
                        Then::Stall => while conn.read(&mut byte).unwrap_or(0) == 1 {},
                        Then::Drip => {
                            while conn.write_all(b"x").is_ok() {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                        }
                    }
                }
                heads.push(seen);
            }
            heads
        });
        (url, served)
    }

    fn answer(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
        let mut a = format!("HTTP/1.1 {status}\r\n");
        for h in headers {
            a.push_str(h);
            a.push_str("\r\n");
        }
        a.push_str("\r\n");
        [a.as_bytes(), body].concat()
    }

    /// A 206 with `body`, its range named `range` and its length stated truly.
    fn part(range: &str, body: &[u8]) -> Vec<u8> {
        let range = format!("Content-Range: bytes {range}");
        let length = format!("Content-Length: {}", body.len());
        answer("206 Partial Content", &[&range, &length], body)
    }

    fn fetcher() -> Fetcher {
        Fetcher::new(Duration::from_secs(5), 1 << 20).unwrap()
    }

    fn range(first: u64, len: u64) -> ByteRange<'static> {
        ByteRange {
            first,
            len,
            if_range: None,
        }
    }

    /// A file of 40 `.` bytes, and its bytes after `call`.
    fn into_file<T>(call: impl FnOnce(&File) -> T) -> (T, Vec<u8>) {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all_at(&[b'.'; 40], 0).unwrap();
        let out = call(&file);
        let mut held = Vec::new();
        file.read_to_end(&mut held).unwrap();
        (out, held)
    }

    /// One bounded range per call, each its own request on one kept connection; the
    /// bytes at their offset and nowhere else; the last window ends with the source.
    #[test]
    fn each_call_asks_one_bounded_range() {
        let data: Vec<u8> = (0..CHUNK * 2 + 9).map(|i| (i % 251) as u8).collect();
        let total = data.len() as u64;
        let window = CHUNK as u64 + 5;
        let tag = "ETag: \"v1\"";
        let named = |a: u64, b: u64| {
            let body = &data[a as usize..=b as usize];
            let range = format!("Content-Range: bytes {a}-{b}/{total}");
            let length = format!("Content-Length: {}", body.len());
            answer("206 Partial Content", &[&range, &length, tag], body)
        };
        let (url, served) = source(vec![vec![
            (named(0, window - 1), Then::Stay),
            (named(window, total - 1), Then::Stay),
        ]]);
        let f = fetcher();
        let file = tempfile::tempfile().unwrap();
        let at = 7;
        let r = f.get_to_file(&url, range(0, window), &file, at).unwrap();
        assert_eq!((r.len, r.total), (window, total));
        assert_eq!(r.validator.as_deref(), Some("\"v1\""));
        let next = ByteRange {
            first: window,
            len: window,
            if_range: r.validator.as_deref(),
        };
        let r = f.get_to_file(&url, next, &file, at + window).unwrap();
        assert_eq!((r.len, r.total), (total - window, total));
        let mut held = Vec::new();
        (&file).read_to_end(&mut held).unwrap();
        assert!(held[..7] == [0; 7] && held[7..] == data, "bytes in place");
        let heads = served.join().unwrap().remove(0);
        assert_eq!(heads.len(), 2, "one request per call");
        for (head, first) in heads.iter().zip([0, window]) {
            let asked = format!("\r\nrange: bytes={first}-{}\r\n", first + window - 1);
            assert!(head.contains(&asked), "{head}");
            assert_eq!(head.matches("range: bytes=").count(), 1, "{head}");
            assert!(head.contains("\r\naccept-encoding: identity\r\n"), "{head}");
        }
        assert!(!heads[0].contains("if-range"), "{}", heads[0]);
        assert!(
            heads[1].contains("\r\nif-range: \"v1\"\r\n"),
            "{}",
            heads[1]
        );
    }

    /// §7.3 (1): the range's length at 64 KiB/s bounds the body, a silent source's and
    /// one that keeps sending below the rate; one request, no retry.
    #[test]
    fn a_stalled_body_fails_within_its_bound() {
        let f = fetcher();
        assert_eq!(f.body_time(16 << 20), Duration::from_secs(256));
        assert_eq!(f.body_time(4 << 20), Duration::from_secs(64));
        for small in [0, 1, 64, CHUNK as u64] {
            assert_eq!(f.body_time(small), MIN_BODY_TIME);
        }
        assert!(f.body_time(u64::MAX) > f.body_time(1 << 40), "no overflow");
        let f = Fetcher {
            min_body_time: Duration::ZERO,
            ..f
        };
        let len = CHUNK as u64 / 4; // 250 ms at the floor rate
        for then in [Then::Stall, Then::Drip] {
            let head = part(&format!("0-{}/{len}", len - 1), &vec![b'x'; len as usize]);
            let cut = head.len() - 4000;
            let (url, served) = source(vec![vec![(head[..cut].to_vec(), then)]]);
            let file = tempfile::tempfile().unwrap();
            let start = std::time::Instant::now();
            let err = f.get_to_file(&url, range(0, len), &file, 0).unwrap_err();
            let took = start.elapsed();
            assert!(matches!(err, RangeError::Stalled), "{err}");
            assert!(took >= Duration::from_millis(200), "{took:?}");
            assert!(took < Duration::from_secs(4), "{took:?}");
            assert!(file.metadata().unwrap().len() < len, "never padded");
            assert_eq!(served.join().unwrap()[0].len(), 1);
        }
    }

    /// §7.3 (1): a source that does not serve the range past the file's start cannot
    /// resume it; the whole file is no part.
    #[test]
    fn a_whole_file_past_its_start_is_refused_unwritten() {
        let whole = answer("200 OK", &["Content-Length: 10"], b"0123456789");
        let get = |answer: &[u8], first, len| {
            let (url, served) = source(vec![vec![(answer.to_vec(), Then::Close)]]);
            let out = into_file(|file| fetcher().get_to_file(&url, range(first, len), file, 3));
            served.join().unwrap();
            out
        };
        for (first, len) in [(1, 9), (4, 2), (10, 5)] {
            let (r, held) = get(&whole, first, len);
            assert!(matches!(r, Err(RangeError::CannotResume)), "{r:?}");
            assert_eq!(held, [b'.'; 40], "nothing of that answer is written");
        }
        // from the start it is the range's own bytes, and never more of them
        for (len, want) in [(4, &b"0123"[..]), (10, b"0123456789"), (30, b"0123456789")] {
            let (r, held) = get(&whole, 0, len);
            let r = r.unwrap();
            assert_eq!((r.len, r.total), (want.len() as u64, 10));
            assert_eq!(&held[3..3 + want.len()], want);
            assert!(held[3 + want.len()..].iter().all(|b| *b == b'.'));
        }
        // no size, or none to speak of: no dataset is empty
        for bad in [
            answer("200 OK", &[], b"0123456789"),
            answer("200 OK", &["Content-Length: 0"], b""),
        ] {
            let (r, held) = get(&bad, 0, 5);
            assert!(matches!(r, Err(RangeError::BadAnswer(_))), "{r:?}");
            assert_eq!(held, [b'.'; 40]);
        }
    }

    /// §7.5 (1): a source may ignore `If-Range`, so the answer's own validator is held to
    /// the one sent. Two versions never mix in a file, at its start either.
    #[test]
    fn an_answer_of_another_version_is_refused_unwritten() {
        const TAG: &str = "\"v1\"";
        const DATE: &str = "Sat, 01 Jan 2028 00:00:00 GMT";
        let get = |first: u64, status: &str, asked, said: &[&str]| {
            let named = format!("Content-Range: bytes {first}-{}/9", first + 3);
            let mut headers = vec!["Content-Length: 4"];
            if status.starts_with("206") {
                headers.push(&named);
            }
            headers.extend(said);
            let bytes = answer(status, &headers, b"abcd");
            let (url, served) = source(vec![vec![(bytes, Then::Close)]]);
            let range = ByteRange {
                first,
                len: 4,
                if_range: Some(asked),
            };
            let out = into_file(|file| fetcher().get_to_file(&url, range, file, 20));
            served.join().unwrap();
            out
        };
        let (part, whole) = ("206 Partial Content", "200 OK");
        let date = format!("Last-Modified: {DATE}");
        let other_date = "Last-Modified: Sun, 02 Jan 2028 00:00:00 GMT";
        for (first, status, asked, said) in [
            (2, part, TAG, &["ETag: \"v2\""][..]),
            (0, part, TAG, &["ETag: \"v2\""]),
            (0, whole, TAG, &["ETag: \"v2\""]),
            // no strong tag of that version, whatever its date
            (2, part, TAG, &["ETag: W/\"v1\"", &date]),
            (2, part, DATE, &[other_date]),
            (0, whole, DATE, &[other_date]),
            // the whole file is what `If-Range` gets for another version
            (0, whole, TAG, &[]),
            (0, whole, DATE, &["ETag: \"v1\""]),
        ] {
            let (r, held) = get(first, status, asked, said);
            let shown = format!("{status} from {first}, {said:?}: {r:?}");
            assert!(matches!(r, Err(RangeError::CannotResume)), "{shown}");
            assert_eq!(held, [b'.'; 40], "{shown}");
        }
        for (first, status, asked, said) in [
            (2, part, TAG, &["ETag: \"v1\"", other_date][..]),
            (0, whole, TAG, &["ETag: \"v1\""]),
            (2, part, DATE, &[&date]),
            (0, whole, DATE, &[&date, "ETag: W/\"v2\""]),
            // a part need not repeat the version it was asked for
            (2, part, TAG, &[]),
            (2, part, DATE, &[]),
        ] {
            let (r, held) = get(first, status, asked, said);
            let shown = format!("{status} from {first}, {said:?}: {r:?}");
            assert!(r.is_ok_and(|r| r.len == 4), "{shown}");
            assert_eq!(&held[19..25], b".abcd.", "{shown}");
        }
    }

    /// A source's words are untrusted: an answer that is not the range asked writes
    /// nothing, and no body leaves a byte outside the range's place.
    #[test]
    fn a_lying_answer_is_refused() {
        let get = |answer: &[u8]| {
            let (url, served) = source(vec![vec![(answer.to_vec(), Then::Close)]]);
            // bytes 2 to 5 of the source, at 20
            let out = into_file(|file| fetcher().get_to_file(&url, range(2, 4), file, 20));
            assert_eq!(served.join().unwrap()[0].len(), 1, "no retry");
            out
        };
        let (r, held) = get(&part("2-5/9", b"abcd"));
        assert_eq!((r.unwrap().total, &held[19..25]), (9, &b".abcd."[..]));
        // the file ends inside the range
        let (r, held) = get(&part("2-3/4", b"ab"));
        assert_eq!((r.unwrap().len, &held[19..25]), (2, &b".ab..."[..]));

        for bad in [
            answer("206 Partial Content", &["Content-Length: 4"], b"abcd"),
            part("0-3/9", b"abcd"),
            part("2-4/9", b"abc"),
            part("2-6/9", b"abcde"),
            part("2-5/*", b"abcd"),
            part("2-5/5", b"abcd"),
            part("2-5/0", b"abcd"),
            part("5-2/9", b"abcd"),
            part("+2-5/9", b"abcd"),
            part("2-5/99999999999999999999", b"abcd"),
            part("-/", b"abcd"),
            part("", b"abcd"),
            // the length of another body
            part("2-5/9", b"abc"),
            part("2-5/9", b"abcde"),
            answer(
                "206 Partial Content",
                &[
                    "Content-Range: bytes 2-5/9",
                    "Content-Length: 4",
                    "Content-Encoding: gzip",
                ],
                b"abcd",
            ),
            answer(
                "206 Partial Content",
                &[
                    "Content-Type: multipart/byteranges; boundary=b",
                    "Content-Length: 4",
                ],
                b"--b-",
            ),
        ] {
            let shown = String::from_utf8_lossy(&bad).into_owned();
            let (r, held) = get(&bad);
            assert!(matches!(r, Err(RangeError::BadAnswer(_))), "{r:?} {shown}");
            assert_eq!(held, [b'.'; 40], "{shown}");
        }
        for code in [204, 302, 404, 416, 500, 503] {
            let head = ["Content-Length: 0", "Location: http://192.0.2.1/x"];
            let (r, held) = get(&answer(&format!("{code} X"), &head, b""));
            assert!(
                matches!(r, Err(RangeError::Status(c)) if c == code),
                "{r:?}"
            );
            assert_eq!(held, [b'.'; 40], "{code}");
        }

        // inside the body: cut short, or chunks that say less or more than the range
        let headers = ["Content-Range: bytes 2-5/9", "Transfer-Encoding: chunked"];
        let chunks = |c: &[u8]| answer("206 Partial Content", &headers, c);
        let short = part("2-5/9", b"abcd");
        let (r, held) = get(&short[..short.len() - 2]);
        assert!(matches!(r, Err(RangeError::Transport(_))), "{r:?}");
        assert_eq!(
            &held[19..25],
            b".ab...",
            "in place, for the caller to refetch"
        );
        let (r, _) = get(&chunks(b"2\r\nab\r\n0\r\n\r\n"));
        assert!(matches!(r, Err(RangeError::BadAnswer(_))), "{r:?}");
        let (r, held) = get(&chunks(b"6\r\nabcdef\r\n0\r\n\r\n"));
        assert!(matches!(r, Err(RangeError::BadAnswer(_))), "{r:?}");
        assert_eq!(&held[19..25], b".abcd.", "never past the range");
        let (r, held) = get(&chunks(b"4\r\nabcd\r\n0\r\n\r\n"));
        assert_eq!((r.unwrap().len, &held[19..25]), (4, &b".abcd."[..]));
    }

    #[test]
    fn a_validator_is_strong_or_a_date() {
        let of = |pairs: &[(&'static str, &str)]| {
            let mut h = ureq::http::HeaderMap::new();
            for (k, v) in pairs {
                h.insert(*k, v.parse().unwrap());
            }
            validator_of(&h)
        };
        let date = "Sat, 01 Jan 2028 00:00:00 GMT";
        assert_eq!(of(&[]), None);
        assert_eq!(of(&[("etag", "\"a\"")]).as_deref(), Some("\"a\""));
        let both = [("etag", "\"a\""), ("last-modified", date)];
        assert_eq!(of(&both).as_deref(), Some("\"a\""));
        for weak in ["W/\"a\"", "\"", "a", ""] {
            assert_eq!(of(&[("etag", weak)]), None, "{weak}");
            let both = [("etag", weak), ("last-modified", date)];
            assert_eq!(of(&both).as_deref(), Some(date), "{weak}");
        }
        assert_eq!(of(&[("etag", &format!("\"{}\"", "a".repeat(255)))]), None);
    }

    /// The scheme rule (§7.3 (2)) and the caller's own range are judged before any
    /// request; a file that takes no bytes is the caller's trouble, not the source's.
    #[test]
    fn a_range_is_judged_before_it_is_asked() {
        // no source listens: a request would be `Transport`
        let gone = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/f", gone.local_addr().unwrap());
        drop(gone);
        let file = tempfile::tempfile().unwrap();
        let ask = |url: &str, first, len, offset| {
            let f = Fetcher::new(Duration::from_secs(1), 1024).unwrap();
            f.get_to_file(url, range(first, len), &file, offset)
        };
        let r = ask(&url, 0, 1024, 0);
        assert!(matches!(r, Err(RangeError::Transport(_))), "{r:?}");
        let most = i64::MAX as u64;
        for (first, len, offset) in [
            (0, 0, 0),
            (0, 1025, 0),
            (u64::MAX, 1, 0),
            (0, 1, u64::MAX),
            (0, 1, most),
        ] {
            let r = ask(&url, first, len, offset);
            assert!(matches!(r, Err(RangeError::BadRange)), "{r:?}");
        }
        for url in ["http://192.0.2.1:9/f", "file:///etc/passwd", ""] {
            let r = ask(url, 0, 1, 0);
            assert!(matches!(r, Err(RangeError::Refused(_))), "{r:?}");
        }
        assert_eq!(file.metadata().unwrap().len(), 0);

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), b"held").unwrap();
        let read_only = File::open(dir.path().join("f")).unwrap();
        let (url, served) = source(vec![vec![(part("0-3/4", b"abcd"), Then::Close)]]);
        let r = fetcher().get_to_file(&url, range(0, 4), &read_only, 0);
        assert!(matches!(r, Err(RangeError::File(_))), "{r:?}");
        served.join().unwrap();
    }
}
