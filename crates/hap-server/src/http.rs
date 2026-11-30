//! HAP's HTTP/1.1 dialect: request parsing, response and event encoding.
//!
//! Pure functions over byte buffers. Sizes are bounded: a request head over
//! [`MAX_HEAD`] bytes or a body over [`MAX_BODY`] bytes is refused, and the
//! caller closes the connection because the stream cannot be resynchronised.
//! Requests are consumed one at a time from the front of the buffer, so
//! pipelined requests are answered in order.

/// Largest accepted request line plus headers.
pub(crate) const MAX_HEAD: usize = 8 * 1024;
/// Largest accepted request body (a `PUT /characteristics` for every
/// characteristic of the bridge is a few kilobytes).
pub(crate) const MAX_BODY: usize = 64 * 1024;
/// Most header lines accepted in one request.
const MAX_HEADERS: usize = 32;
const HEAD_END: &[u8] = b"\r\n\r\n";

/// Request methods HAP uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    /// `GET`
    Get,
    /// `PUT`
    Put,
    /// `POST`
    Post,
    /// Anything else: answered 405 or 404.
    Other,
}

/// One parsed HTTP request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    /// Its method.
    pub method: Method,
    /// Target path without the query, e.g. `/characteristics`.
    pub path: String,
    /// Raw query string after `?`, empty when absent.
    pub query: String,
    /// Body bytes (`Content-Length` of them).
    pub body: Vec<u8>,
}

/// Why the byte stream is not a request this server accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// Not HTTP/1.x.
    Malformed,
    /// Over [`MAX_HEAD`], [`MAX_BODY`] or the header count.
    TooLarge,
    /// Valid HTTP that HAP never uses (`Transfer-Encoding`).
    Unsupported,
}

impl ParseError {
    /// The response sent before closing the connection.
    pub(crate) fn response(self) -> Response {
        let status = match self {
            Self::Malformed => HttpStatus::BAD_REQUEST,
            Self::TooLarge => HttpStatus::PAYLOAD_TOO_LARGE,
            Self::Unsupported => HttpStatus::NOT_IMPLEMENTED,
        };
        Response::empty(status)
    }
}

/// The request line and the headers this server reads.
struct Head<'a> {
    method: Method,
    target: &'a str,
    content_length: usize,
}

/// Remove and return the first complete request in `buffer`.
/// `Ok(None)` means more bytes are needed.
pub(crate) fn parse(buffer: &mut Vec<u8>) -> Result<Option<Request>, ParseError> {
    skip_blank_lines(buffer);
    let Some(head_len) = head_length(buffer)? else {
        return Ok(None);
    };
    let head = parse_head(buffer.get(..head_len).unwrap_or_default())?;
    let start = head_len + HEAD_END.len();
    let end = start + head.content_length;
    let Some(body) = buffer.get(start..end) else {
        return Ok(None);
    };
    let (path, query) = head.target.split_once('?').unwrap_or((head.target, ""));
    let request = Request {
        method: head.method,
        path: path.to_owned(),
        query: query.to_owned(),
        body: body.to_vec(),
    };
    buffer.drain(..end);
    Ok(Some(request))
}

/// RFC 9112 §2.2: a server should ignore empty lines before a request line.
fn skip_blank_lines(buffer: &mut Vec<u8>) {
    let blank = buffer.chunks(2).take_while(|pair| *pair == b"\r\n").count();
    buffer.drain(..blank * 2);
}

/// Length of the request head (without the blank line), once complete.
fn head_length(buffer: &[u8]) -> Result<Option<usize>, ParseError> {
    match buffer.windows(HEAD_END.len()).position(|w| w == HEAD_END) {
        Some(length) if length <= MAX_HEAD => Ok(Some(length)),
        None if buffer.len() < MAX_HEAD + HEAD_END.len() => Ok(None),
        _ => Err(ParseError::TooLarge),
    }
}

fn parse_head(head: &[u8]) -> Result<Head<'_>, ParseError> {
    let text = std::str::from_utf8(head).map_err(|_| ParseError::Malformed)?;
    let mut lines = text.split("\r\n");
    let (method, target) = parse_request_line(lines.next().unwrap_or_default())?;
    let content_length = parse_headers(lines)?;
    Ok(Head {
        method,
        target,
        content_length,
    })
}

fn parse_request_line(line: &str) -> Result<(Method, &str), ParseError> {
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ParseError::Malformed);
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(ParseError::Malformed);
    }
    let method = match method {
        "GET" => Method::Get,
        "PUT" => Method::Put,
        "POST" => Method::Post,
        _ => Method::Other,
    };
    Ok((method, target))
}

/// Returns the body length; refuses what HAP never sends.
fn parse_headers<'a>(lines: impl Iterator<Item = &'a str>) -> Result<usize, ParseError> {
    let mut content_length = None;
    for (index, line) in lines.enumerate() {
        if index >= MAX_HEADERS {
            return Err(ParseError::TooLarge);
        }
        let (name, value) = line.split_once(':').ok_or(ParseError::Malformed)?;
        let name = name.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(ParseError::Unsupported);
        }
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(merge_length(content_length, value.trim())?);
        }
    }
    Ok(content_length.unwrap_or(0))
}

/// A repeated `Content-Length` must agree (RFC 9112 §6.3).
fn merge_length(seen: Option<usize>, value: &str) -> Result<usize, ParseError> {
    let length: usize = value.parse().map_err(|_| ParseError::Malformed)?;
    if seen.is_some_and(|previous| previous != length) {
        return Err(ParseError::Malformed);
    }
    if length > MAX_BODY {
        return Err(ParseError::TooLarge);
    }
    Ok(length)
}

/// An HTTP status line's code and reason phrase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HttpStatus {
    code: u16,
    reason: &'static str,
}

impl HttpStatus {
    /// Success with a body.
    pub(crate) const OK: Self = Self::new(200, "OK");
    /// Every write succeeded.
    pub(crate) const NO_CONTENT: Self = Self::new(204, "No Content");
    /// Per-characteristic statuses follow.
    pub(crate) const MULTI_STATUS: Self = Self::new(207, "Multi-Status");
    /// Unparseable request, or `/identify` while paired.
    pub(crate) const BAD_REQUEST: Self = Self::new(400, "Bad Request");
    /// Unknown path.
    pub(crate) const NOT_FOUND: Self = Self::new(404, "Not Found");
    /// Known path, wrong method.
    pub(crate) const METHOD_NOT_ALLOWED: Self = Self::new(405, "Method Not Allowed");
    /// Over the size bounds.
    pub(crate) const PAYLOAD_TOO_LARGE: Self = Self::new(413, "Payload Too Large");
    /// HAP: the resource needs a pair-verified session.
    pub(crate) const AUTHORIZATION_REQUIRED: Self =
        Self::new(470, "Connection Authorization Required");
    /// Valid HTTP this server does not implement.
    pub(crate) const NOT_IMPLEMENTED: Self = Self::new(501, "Not Implemented");

    const fn new(code: u16, reason: &'static str) -> Self {
        Self { code, reason }
    }
}

/// Body media types HAP uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentType {
    /// `application/hap+json`
    HapJson,
    /// `application/pairing+tlv8`
    PairingTlv8,
}

impl ContentType {
    fn as_str(self) -> &'static str {
        match self {
            Self::HapJson => "application/hap+json",
            Self::PairingTlv8 => "application/pairing+tlv8",
        }
    }
}

/// One HTTP response.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Response {
    /// Status line.
    pub status: HttpStatus,
    /// Media type and bytes, if any.
    pub body: Option<(ContentType, Vec<u8>)>,
}

impl Response {
    /// A response without a body.
    pub(crate) fn empty(status: HttpStatus) -> Self {
        Self { status, body: None }
    }

    /// An `application/hap+json` response.
    pub(crate) fn json(status: HttpStatus, body: Vec<u8>) -> Self {
        Self {
            status,
            body: Some((ContentType::HapJson, body)),
        }
    }

    /// A pairing endpoint's `200 OK` TLV8 response.
    pub(crate) fn tlv8(body: Vec<u8>) -> Self {
        Self {
            status: HttpStatus::OK,
            body: Some((ContentType::PairingTlv8, body)),
        }
    }

    /// Wire bytes. Always sized with `Content-Length` (iOS can stall on
    /// chunked bodies, `hap_protocol.py:122`); a 204 carries no headers.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out =
            format!("HTTP/1.1 {} {}\r\n", self.status.code, self.status.reason).into_bytes();
        match &self.body {
            Some((kind, body)) => {
                out.extend(head_fields(*kind, body.len()).as_bytes());
                out.extend(body);
            }
            None if self.status == HttpStatus::NO_CONTENT => out.extend(b"\r\n"),
            None => out.extend(b"Content-Length: 0\r\n\r\n"),
        }
        out
    }
}

fn head_fields(kind: ContentType, length: usize) -> String {
    format!(
        "Content-Type: {}\r\nContent-Length: {length}\r\n\r\n",
        kind.as_str()
    )
}

/// An `EVENT/1.0` notification message carrying a JSON body.
pub(crate) fn event(body: &[u8]) -> Vec<u8> {
    let mut out = b"EVENT/1.0 200 OK\r\n".to_vec();
    out.extend(head_fields(ContentType::HapJson, body.len()).as_bytes());
    out.extend(body);
    out
}

/// Decode `%XX` escapes in a query component. `None` if an escape is bad.
pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        out.push(u8::try_from(high * 16 + low).ok()?);
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(bytes: &[u8]) -> (Vec<Request>, Vec<u8>) {
        let mut buffer = bytes.to_vec();
        let mut requests = Vec::new();
        while let Some(request) = parse(&mut buffer).unwrap() {
            requests.push(request);
        }
        (requests, buffer)
    }

    #[test]
    fn parses_aiohomekit_style_requests() {
        // Exactly what aiohomekit's HomeKitConnection.request sends.
        let raw = b"PUT /characteristics HTTP/1.1\r\nHost: lights._hap._tcp.local\r\n\
                    Content-Type: application/hap+json\r\nContent-Length: 13\r\n\r\n\
                    {\"a\":[1,2,3]}";
        let (requests, rest) = parse_all(raw);
        assert_eq!(
            requests,
            vec![Request {
                method: Method::Put,
                path: "/characteristics".into(),
                query: String::new(),
                body: b"{\"a\":[1,2,3]}".to_vec(),
            }]
        );
        assert!(rest.is_empty());
    }

    #[test]
    fn splits_pipelined_requests_and_keeps_partial_tail() {
        let raw = b"GET /accessories HTTP/1.1\r\n\r\n\
                    GET /characteristics?id=1.2,1.3&ev=1 HTTP/1.1\r\nHost: x\r\n\r\n\
                    POST /pairings HTTP/1.1\r\nContent-Length: 5\r\n\r\nab";
        let (requests, rest) = parse_all(raw);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].path, "/accessories");
        assert_eq!(requests[1].query, "id=1.2,1.3&ev=1");
        assert!(rest.starts_with(b"POST /pairings"));

        let mut buffer = rest;
        buffer.extend(b"cde");
        let request = parse(&mut buffer).unwrap().unwrap();
        assert_eq!(
            (request.method, request.body),
            (Method::Post, b"abcde".to_vec())
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn waits_for_more_bytes() {
        for partial in [&b"GET /acc"[..], b"GET /accessories HTTP/1.1\r\n", b"\r\n"] {
            let mut buffer = partial.to_vec();
            assert_eq!(parse(&mut buffer), Ok(None));
        }
    }

    #[test]
    fn refuses_what_hap_never_sends() {
        let cases: [(&[u8], ParseError); 6] = [
            (b"GET\r\n\r\n", ParseError::Malformed),
            (b"GET /x SPDY/3\r\n\r\n", ParseError::Malformed),
            (
                b"GET /x HTTP/1.1\r\nno-colon\r\n\r\n",
                ParseError::Malformed,
            ),
            (
                b"PUT /x HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\n",
                ParseError::Malformed,
            ),
            (
                b"PUT /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
                ParseError::Unsupported,
            ),
            (
                b"PUT /x HTTP/1.1\r\nContent-Length: 999999\r\n\r\n",
                ParseError::TooLarge,
            ),
        ];
        for (raw, error) in cases {
            assert_eq!(parse(&mut raw.to_vec()), Err(error), "{raw:?}");
        }
        let mut endless = b"GET /x HTTP/1.1\r\n".to_vec();
        endless.resize(MAX_HEAD + 10, b'a');
        assert_eq!(parse(&mut endless), Err(ParseError::TooLarge));
    }

    #[test]
    fn encodes_responses_like_pyhap() {
        // Vectors: h11 0.16 as driven by pyhap 5.0.0's HAPServerProtocol.send_response.
        assert_eq!(
            Response::empty(HttpStatus::NO_CONTENT).encode(),
            b"HTTP/1.1 204 No Content\r\n\r\n"
        );
        let body = br#"{"characteristics":[{"aid":1,"iid":2,"status":-70402}]}"#.to_vec();
        assert_eq!(
            Response::json(HttpStatus::MULTI_STATUS, body).encode(),
            b"HTTP/1.1 207 Multi-Status\r\nContent-Type: application/hap+json\r\n\
              Content-Length: 55\r\n\r\n\
              {\"characteristics\":[{\"aid\":1,\"iid\":2,\"status\":-70402}]}"
        );
        assert_eq!(
            Response::tlv8(vec![6, 1, 4]).encode(),
            b"HTTP/1.1 200 OK\r\nContent-Type: application/pairing+tlv8\r\n\
              Content-Length: 3\r\n\r\n\x06\x01\x04"
        );
        assert_eq!(
            Response::empty(HttpStatus::NOT_FOUND).encode(),
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"
        );
    }

    #[test]
    fn encodes_events_like_pyhap() {
        // Vector: pyhap.hap_event.create_hap_event (a fictional 10-digit aid).
        let body = br#"{"characteristics":[{"aid":1234567890,"iid":10,"value":false},{"aid":1234567890,"iid":11,"value":42}]}"#;
        let expected = [
            &b"EVENT/1.0 200 OK\r\nContent-Type: application/hap+json\r\nContent-Length: 102\r\n\r\n"[..],
            body,
        ]
        .concat();
        assert_eq!(event(body), expected);
    }

    #[test]
    fn percent_decodes_query_components() {
        assert_eq!(percent_decode("1.2%2C1.3").as_deref(), Some("1.2,1.3"));
        assert_eq!(percent_decode("1.2,1.3").as_deref(), Some("1.2,1.3"));
        assert_eq!(percent_decode("%2"), None);
        assert_eq!(percent_decode("%zz"), None);
    }
}
