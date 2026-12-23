//! Minimal HTTP/1.1 request parser and response writer over any `Read + Write`
//! stream (plain `TcpStream` or `rustls::StreamOwned`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};

pub const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
pub const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;
pub const MAX_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_HEADER_COUNT: usize = 128;
pub const MAX_CHUNK_LINE_BYTES: usize = 4 * 1024;
pub const MAX_CHUNK_TRAILERS: usize = 32;

#[derive(Debug)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub keep_alive: bool,
}

#[derive(Debug)]
pub enum ParseError {
    Eof,
    BadRequest(String),
    BodyTooLarge,
}

/// Read a single `\n`-terminated line from `reader` without ever buffering more
/// than `max_bytes` bytes (prevents unbounded allocation / OOM DoS on streams
/// without newlines).
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    too_long_msg: &str,
    eof_on_io_reset: bool,
) -> Result<Option<String>, ParseError> {
    if max_bytes == 0 {
        return Err(ParseError::BadRequest(too_long_msg.into()));
    }
    let mut buf = Vec::with_capacity(max_bytes.min(256));
    loop {
        let avail = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e)
                if eof_on_io_reset
                    && buf.is_empty()
                    && matches!(
                        e.kind(),
                        ErrorKind::TimedOut
                            | ErrorKind::WouldBlock
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::BrokenPipe
                            | ErrorKind::UnexpectedEof
                    ) =>
            {
                return Err(ParseError::Eof);
            }
            Err(e) => return Err(ParseError::BadRequest(e.to_string())),
        };
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Err(ParseError::BadRequest(too_long_msg.into()));
            }
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            break;
        } else {
            let take = avail.len();
            if buf.len().saturating_add(take) > max_bytes {
                reader.consume(take);
                return Err(ParseError::BadRequest(too_long_msg.into()));
            }
            buf.extend_from_slice(avail);
            reader.consume(take);
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| ParseError::BadRequest("invalid UTF-8 in HTTP line".into()))
}

/// Read a single HTTP/1.1 request from `stream`, enforcing `max_body_bytes`.
pub fn read_http_request<R: Read>(
    stream: R,
    max_body_bytes: usize,
) -> Result<HttpRequest, ParseError> {
    let mut reader = BufReader::new(stream);
    read_http_request_from_reader(&mut reader, max_body_bytes)
}

/// Read a single HTTP/1.1 request from an existing [`BufRead`] (preserving any
/// buffered bytes across HTTP/1.1 keep-alive requests).
pub fn read_http_request_from_reader<R: BufRead>(
    reader: &mut R,
    max_body_bytes: usize,
) -> Result<HttpRequest, ParseError> {
    let Some(req_line_raw) =
        read_line_bounded(reader, MAX_REQUEST_LINE_BYTES, "request line too large", true)?
    else {
        return Err(ParseError::Eof);
    };
    let req_line = req_line_raw.trim_end_matches(['\r', '\n']);
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ParseError::BadRequest("missing method".into()))?
        .to_ascii_uppercase();
    let raw_target = parts
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ParseError::BadRequest("missing target".into()))?
        .to_string();
    let version = parts.next().unwrap_or("HTTP/1.1");
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (raw_target.clone(), None),
    };

    let mut headers = HashMap::new();
    let mut header_bytes = req_line_raw.len();
    loop {
        let remaining = MAX_HEADER_BYTES.saturating_sub(header_bytes);
        if remaining == 0 {
            return Err(ParseError::BadRequest("headers too large".into()));
        }
        let line_limit = MAX_HEADER_LINE_BYTES.min(remaining);
        let Some(line) =
            read_line_bounded(reader, line_limit, "header line too large", false)?
        else {
            break;
        };
        header_bytes += line.len();
        if header_bytes > MAX_HEADER_BYTES {
            return Err(ParseError::BadRequest("headers too large".into()));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADER_COUNT {
            return Err(ParseError::BadRequest("too many headers".into()));
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            headers.entry(key).or_insert(val);
        }
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        read_chunked_body(reader, max_body_bytes)?
    } else if let Some(cl_raw) = headers.get("content-length") {
        let len: usize = cl_raw
            .trim()
            .parse()
            .map_err(|_| ParseError::BadRequest("invalid content-length".into()))?;
        if len > max_body_bytes {
            return Err(ParseError::BodyTooLarge);
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| ParseError::BadRequest(format!("incomplete body: {e}")))?;
        buf
    } else {
        Vec::new()
    };

    let conn_header = headers
        .get("connection")
        .map(|v| v.to_ascii_lowercase());
    let keep_alive = if version.eq_ignore_ascii_case("HTTP/1.0") {
        conn_header
            .as_deref()
            .is_some_and(|v| v.contains("keep-alive"))
    } else {
        !conn_header
            .as_deref()
            .is_some_and(|v| v.contains("close"))
    };

    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
        keep_alive,
    })
}

fn read_chunked_body<R: BufRead>(
    reader: &mut R,
    max_body_bytes: usize,
) -> Result<Vec<u8>, ParseError> {
    let mut out = Vec::new();
    loop {
        let Some(size_line) =
            read_line_bounded(reader, MAX_CHUNK_LINE_BYTES, "chunk size line too large", false)?
        else {
            return Err(ParseError::BadRequest("unexpected EOF in chunked body".into()));
        };
        let hex_part = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| ParseError::BadRequest("invalid chunk size".into()))?;
        if chunk_len == 0 {
            // Consume bounded trailing headers/CRLF.
            for trailer_idx in 0..=MAX_CHUNK_TRAILERS {
                let Some(trailer) = read_line_bounded(
                    reader,
                    MAX_CHUNK_LINE_BYTES,
                    "chunk trailer line too large",
                    false,
                )?
                else {
                    break;
                };
                if trailer.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
                if trailer_idx == MAX_CHUNK_TRAILERS {
                    return Err(ParseError::BadRequest("too many chunk trailers".into()));
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > max_body_bytes {
            return Err(ParseError::BodyTooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|e| ParseError::BadRequest(format!("incomplete chunk: {e}")))?;
        // Consume CRLF after chunk data.
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| ParseError::BadRequest("missing chunk terminator".into()))?;
        if crlf != *b"\r\n" {
            return Err(ParseError::BadRequest("invalid chunk terminator".into()));
        }
    }
    Ok(out)
}

pub fn write_http_response<W: Write>(
    stream: &mut W,
    status: u16,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    write_http_response_with_connection(stream, status, content_type, extra_headers, body, false)
}

pub fn write_http_response_with_connection<W: Write>(
    stream: &mut W,
    status: u16,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    keep_alive: bool,
) -> std::io::Result<()> {
    let reason = reason_phrase(status);
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let mut buf = Vec::with_capacity(256 + body.len());
    use std::io::Write as _;
    let _ = if status == 204 {
        write!(
            buf,
            "HTTP/1.1 {status} {reason}\r\nConnection: {conn}\r\n"
        )
    } else {
        write!(
            buf,
            "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: {conn}\r\n",
            body.len()
        )
    };
    for (k, v) in extra_headers {
        buf.extend_from_slice(k.as_bytes());
        buf.extend_from_slice(b": ");
        buf.extend_from_slice(v.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    buf.extend_from_slice(b"\r\n");
    if status != 204 {
        buf.extend_from_slice(body);
    }
    stream.write_all(&buf)?;
    stream.flush()
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        100..=199 => "Informational",
        200..=299 => "OK",
        300..=399 => "Redirection",
        400..=499 => "Client Error",
        500..=599 => "Server Error",
        _ => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_content_length_and_chunked_requests() {
        let raw = b"POST /createAction?x=1 HTTP/1.1\r\nHost: 127.0.0.1:3321\r\nOrigin: https://app.test\r\nContent-Length: 7\r\n\r\n{\"a\":1}";
        let req = read_http_request(Cursor::new(&raw[..]), 1024).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/createAction");
        assert_eq!(req.headers.get("origin").map(String::as_str), Some("https://app.test"));
        assert_eq!(req.body, br#"{"a":1}"#);

        let chunked = b"POST /ping HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
        let req2 = read_http_request(Cursor::new(&chunked[..]), 1024).unwrap();
        assert_eq!(req2.body, b"hello");

        // Body too large rejected.
        let big = b"POST /big HTTP/1.1\r\nContent-Length: 500\r\n\r\n";
        assert!(matches!(
            read_http_request(Cursor::new(&big[..]), 100),
            Err(ParseError::BodyTooLarge)
        ));
    }

    #[test]
    fn rejects_unbounded_request_line_before_oom() {
        // Infinite stream without newline must fail immediately once MAX_REQUEST_LINE_BYTES is exceeded.
        let err = read_http_request(std::io::repeat(b'A'), 1024).unwrap_err();
        assert!(matches!(err, ParseError::BadRequest(ref m) if m.contains("request line too large")), "{err:?}");
    }

    #[test]
    fn rejects_unbounded_header_line_and_header_count_before_oom() {
        // Valid request line followed by an infinite newline-free header line.
        let stream = Cursor::new(&b"GET /health HTTP/1.1\r\nX-Evil: "[..]).chain(std::io::repeat(b'B'));
        let err = read_http_request(stream, 1024).unwrap_err();
        assert!(matches!(err, ParseError::BadRequest(ref m) if m.contains("header line too large")), "{err:?}");

        // Total headers exceeding MAX_HEADER_BYTES across multiple bounded lines.
        let mut raw = b"GET /health HTTP/1.1\r\n".to_vec();
        for i in 0..10 {
            raw.extend_from_slice(format!("X-Pad-{i}: {}\r\n", "v".repeat(8 * 1024)).as_bytes());
        }
        raw.extend_from_slice(b"\r\n");
        let err_total = read_http_request(Cursor::new(raw), 1024).unwrap_err();
        assert!(matches!(err_total, ParseError::BadRequest(_)), "{err_total:?}");

        // Too many headers.
        let mut many = b"GET /health HTTP/1.1\r\n".to_vec();
        for i in 0..=MAX_HEADER_COUNT {
            many.extend_from_slice(format!("X-H-{i}: 1\r\n").as_bytes());
        }
        many.extend_from_slice(b"\r\n");
        let err_many = read_http_request(Cursor::new(many), 1024).unwrap_err();
        assert!(matches!(err_many, ParseError::BadRequest(ref m) if m.contains("too many headers")), "{err_many:?}");
    }

    #[test]
    fn rejects_unbounded_chunk_lines_before_oom() {
        // Infinite newline-free chunk size line.
        let stream = Cursor::new(&b"POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"[..])
            .chain(std::io::repeat(b'F'));
        let err = read_http_request(stream, 1024).unwrap_err();
        assert!(matches!(err, ParseError::BadRequest(ref m) if m.contains("chunk size line too large")), "{err:?}");

        // Infinite newline-free chunk trailer line.
        let stream2 = Cursor::new(&b"POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Trailer: "[..])
            .chain(std::io::repeat(b'T'));
        let err2 = read_http_request(stream2, 1024).unwrap_err();
        assert!(matches!(err2, ParseError::BadRequest(ref m) if m.contains("chunk trailer line too large")), "{err2:?}");
    }

    #[test]
    fn reason_phrase_never_maps_unknown_error_status_to_ok() {
        assert_eq!(reason_phrase(201), "Created");
        assert_eq!(reason_phrase(409), "Conflict");
        assert_eq!(reason_phrase(422), "Unprocessable Content");
        assert_eq!(reason_phrase(502), "Bad Gateway");
        assert_eq!(reason_phrase(499), "Client Error");
        assert_eq!(reason_phrase(599), "Server Error");
        assert_eq!(reason_phrase(302), "Redirection");
        assert_eq!(reason_phrase(999), "Unknown");
        assert_ne!(reason_phrase(418), "OK");
        assert_ne!(reason_phrase(502), "OK");
    }
}
