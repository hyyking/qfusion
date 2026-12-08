//! HTTP URL parsing, socket transport, and response streaming.

use super::*;
#[derive(Clone, Debug)]

pub(super) struct ParsedUrl {
    host: String,

    port: u16,

    authority_header: String,

    base_path: String,
}

pub(super) fn parse_url(url: &str) -> Result<ParsedUrl, DownloadError> {
    if url.is_empty()
        || url
            .as_bytes()
            .iter()
            .any(|b| b.is_ascii_control() || *b == b' ')
    {
        return Err(DownloadError::InvalidUrl(
            "controls or whitespace are not allowed".into(),
        ));
    }

    if !url.starts_with("http://") {
        return Err(DownloadError::InvalidUrl(
            "only http:// URLs are supported".into(),
        ));
    }

    let rest = &url[7..];

    if rest.contains('@') {
        return Err(DownloadError::InvalidUrl(
            "credentials are not allowed".into(),
        ));
    }

    if rest.contains('#') {
        return Err(DownloadError::InvalidUrl(
            "fragments are not allowed".into(),
        ));
    }

    if rest.contains('?') {
        return Err(DownloadError::InvalidUrl(
            "query strings are not allowed".into(),
        ));
    }

    let (authority, base) = rest.split_once('/').map_or((rest, ""), |(a, b)| (a, b));

    let mut base_path = if base.is_empty() {
        String::new()
    } else {
        format!("/{base}")
    };

    if authority.is_empty() {
        return Err(DownloadError::InvalidUrl("missing host".into()));
    }

    let (host, port) = if let Some(ip_tail) = authority.strip_prefix('[') {
        let close = ip_tail.find(']').ok_or(DownloadError::InvalidUrl(
            "invalid bracketed IPv6 authority".into(),
        ))?;

        let ip_text = &ip_tail[..close];

        if ip_text.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(DownloadError::InvalidUrl("invalid IPv6 host".into()));
        }

        let tail = &ip_tail[close + 1..];

        let port = if tail.is_empty() {
            80
        } else if let Some(text) = tail.strip_prefix(':') {
            if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(DownloadError::InvalidUrl("invalid port".into()));
            }

            text.parse::<u16>()
                .map_err(|_| DownloadError::InvalidUrl("invalid port".into()))?
        } else {
            return Err(DownloadError::InvalidUrl("invalid IPv6 authority".into()));
        };

        (ip_text.to_string(), port)
    } else if authority.contains(':') {
        let mut parts = authority.rsplitn(2, ':');

        let port_text = parts.next().unwrap_or_default();

        let host = parts.next().unwrap_or_default();

        if host.is_empty()
            || host.contains(':')
            || port_text.is_empty()
            || !port_text.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(DownloadError::InvalidUrl("invalid host or port".into()));
        }

        let port = port_text
            .parse::<u16>()
            .map_err(|_| DownloadError::InvalidUrl("invalid port".into()))?;

        (host.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };

    if port == 0 {
        return Err(DownloadError::InvalidUrl("port zero is not allowed".into()));
    }

    if base_path.contains('\r')
        || base_path.contains('\n')
        || base_path.contains('\\')
        || base_path
            .as_bytes()
            .iter()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(DownloadError::InvalidUrl("unsafe base path".into()));
    }

    while base_path.ends_with('/') {
        base_path.pop();
    }

    for segment in base_path.split('/').skip(1) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(DownloadError::InvalidUrl(
                "unsafe base path components".into(),
            ));
        }

        if segment
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && !matches!(b, b'.' | b'-' | b'_' | b'~'))
        {
            return Err(DownloadError::InvalidUrl(
                "unsafe base path characters".into(),
            ));
        }
    }

    let authority_header = if authority.starts_with('[') {
        if port == 80 {
            format!("[{host}]")
        } else {
            format!("[{host}]:{port}")
        }
    } else if port == 80 {
        host.clone()
    } else {
        format!("{}:{port}", host)
    };

    Ok(ParsedUrl {
        host,

        port,

        authority_header,

        base_path,
    })
}

pub(super) fn read_headers(
    stream: &mut TcpStream,

    cancel: &CancelState,
) -> Result<(u16, Vec<(String, String)>), DownloadError> {
    let mut bytes = Vec::new();

    let mut byte = [0u8; 1];

    loop {
        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }

        if bytes.len() >= HEADER_LIMIT {
            return Err(DownloadError::HttpHeader(
                "header block exceeds 64 KiB".into(),
            ));
        }

        let count = stream.read(&mut byte).map_err(|e| {
            if cancel.is_cancelled() {
                DownloadError::Canceled
            } else if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                DownloadError::Timeout
            } else {
                DownloadError::Io(format!("HTTP header read failed: {e}"))
            }
        })?;

        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }

        if count == 0 {
            return Err(DownloadError::EarlyEof);
        }

        bytes.push(byte[0]);

        if bytes.len() >= 4 && bytes[bytes.len() - 4..] == *b"\r\n\r\n" {
            break;
        }
    }

    let text = String::from_utf8(bytes)
        .map_err(|_| DownloadError::HttpHeader("response headers are not UTF-8".into()))?;

    let mut lines = text.split("\r\n");

    let status_line = lines.next().unwrap_or_default();

    let mut parts = status_line.split_whitespace();

    let http = parts.next().unwrap_or_default();

    let status_text = parts.next().unwrap_or_default();

    if (http != "HTTP/1.0" && http != "HTTP/1.1")
        || status_text.len() != 3
        || !status_text.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(DownloadError::HttpHeader(format!(
            "malformed status line: {status_line}"
        )));
    }

    let status = status_text
        .parse::<u16>()
        .map_err(|_| DownloadError::HttpHeader(format!("malformed status: {status_text}")))?;

    let mut headers = Vec::new();

    for line in lines {
        if line.is_empty() {
            continue;
        }

        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| DownloadError::HttpHeader(format!("malformed header line: {line}")))?;

        if name.is_empty()
            || name
                .as_bytes()
                .iter()
                .any(|b| !b.is_ascii() || matches!(b, b' ' | b':' | b'\t'))
        {
            return Err(DownloadError::HttpHeader("invalid header name".into()));
        }

        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }

    Ok((status, headers))
}

pub(super) fn header_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .collect()
}

pub(super) fn parse_content_length(headers: &[(String, String)]) -> Result<u64, DownloadError> {
    let values = header_values(headers, "content-length");

    if values.len() != 1 {
        if values.is_empty() {
            return Err(DownloadError::HttpHeader("missing Content-Length".into()));
        }

        return Err(DownloadError::ContentLengthMismatch(
            "duplicate or ambiguous Content-Length".into(),
        ));
    }

    let text = values[0];

    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DownloadError::ContentLengthMismatch(text.into()));
    }

    text.parse::<u64>()
        .map_err(|_| DownloadError::ContentLengthMismatch(text.into()))
}

pub(super) fn parse_content_range(
    headers: &[(String, String)],

    prefix: u64,

    total: u64,
) -> Result<(), DownloadError> {
    let values = header_values(headers, "content-range");

    if values.len() != 1 {
        return Err(DownloadError::RangeMismatch(
            "missing or duplicate Content-Range".into(),
        ));
    }

    let text = values[0];

    let rest = text
        .strip_prefix("bytes ")
        .ok_or_else(|| DownloadError::RangeMismatch("only byte ranges are accepted".into()))?;

    let (range, range_total) = rest
        .split_once('/')
        .ok_or_else(|| DownloadError::RangeMismatch("malformed Content-Range".into()))?;

    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| DownloadError::RangeMismatch("malformed byte range".into()))?;

    if [start, end, range_total]
        .iter()
        .any(|v| v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(DownloadError::RangeMismatch(
            "malformed numeric range".into(),
        ));
    }

    let start = start
        .parse::<u64>()
        .map_err(|_| DownloadError::RangeMismatch("invalid start".into()))?;

    let end = end
        .parse::<u64>()
        .map_err(|_| DownloadError::RangeMismatch("invalid end".into()))?;

    let range_total = range_total
        .parse::<u64>()
        .map_err(|_| DownloadError::RangeMismatch("invalid total".into()))?;

    if start != prefix || end != total.saturating_sub(1) || range_total != total || end < start {
        return Err(DownloadError::RangeMismatch(format!(
            "expected bytes {prefix}-{} / {total}",
            total.saturating_sub(1)
        )));
    }

    Ok(())
}

pub(super) fn connect(url: &ParsedUrl, cancel: &CancelState) -> Result<TcpStream, DownloadError> {
    let addresses = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| DownloadError::Io(format!("DNS resolution failed for {}: {e}", url.host)))?;

    let mut last = None;

    for address in addresses {
        match TcpStream::connect_timeout(&address, NETWORK_TIMEOUT) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(NETWORK_TIMEOUT))
                    .map_err(|e| DownloadError::Io(format!("cannot set read timeout: {e}")))?;

                stream
                    .set_write_timeout(Some(NETWORK_TIMEOUT))
                    .map_err(|e| DownloadError::Io(format!("cannot set write timeout: {e}")))?;

                cancel.set_socket(
                    stream
                        .try_clone()
                        .map_err(|e| DownloadError::Io(format!("cannot clone socket: {e}")))?,
                );

                if cancel.is_cancelled() {
                    let _ = stream.shutdown(Shutdown::Both);
                    return Err(DownloadError::Canceled);
                }

                return Ok(stream);
            }

            Err(e) => last = Some(e),
        }
    }

    Err(DownloadError::Io(format!(
        "cannot connect to {}:{}: {}",
        url.host,
        url.port,
        last.map_or_else(|| "no addresses".into(), |e| e.to_string())
    )))
}

pub(super) fn send_request(
    stream: &mut TcpStream,

    url: &ParsedUrl,

    pak: &qf_protocol::PakDescriptor,

    client_id: qf_protocol::ClientId,

    token: qf_protocol::SessionToken,

    prefix: u64,

    cancel: &CancelState,
) -> Result<(), DownloadError> {
    let digest = format_hex(&pak.sha256);

    let mut text = format!(
        "GET {}/files/{digest}.pk3 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nX-QF-Session: {}:{}\r\n",
        url.base_path,
        url.authority_header,
        client_id.get(),
        token.get()
    );

    if prefix > 0 {
        text.push_str(&format!(
            "Range: bytes={prefix}-{}\r\n",
            pak.size_bytes.saturating_sub(1)
        ));
    }

    text.push_str("\r\n");

    if cancel.is_cancelled() {
        return Err(DownloadError::Canceled);
    }

    stream.write_all(text.as_bytes()).map_err(|e| {
        if cancel.is_cancelled() {
            DownloadError::Canceled
        } else if matches!(
            e.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ) {
            DownloadError::Timeout
        } else {
            DownloadError::Io(format!("cannot send HTTP request: {e}"))
        }
    })
}

pub(super) fn ensure_no_extra_bytes(
    stream: &mut TcpStream,

    cancel: &CancelState,
) -> Result<(), DownloadError> {
    if cancel.is_cancelled() {
        return Err(DownloadError::Canceled);
    }

    let mut extra = [0u8; 1];

    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .ok();

    match stream.read(&mut extra) {
        Ok(0) => {
            if cancel.is_cancelled() {
                Err(DownloadError::Canceled)
            } else {
                Ok(())
            }
        }

        Ok(_) => {
            if cancel.is_cancelled() {
                Err(DownloadError::Canceled)
            } else {
                Err(DownloadError::ExtraBytes)
            }
        }

        Err(_e) if cancel.is_cancelled() => Err(DownloadError::Canceled),

        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(())
        }

        Err(e) => Err(DownloadError::Io(format!("cannot check HTTP EOF: {e}"))),
    }
}

pub(super) fn report_progress(
    cancel: &CancelState,
    progress_tx: &mpsc::Sender<DownloadProgress>,
    progress: DownloadProgress,
) {
    cancel.record_progress(progress);
    progress_tx.send(progress).ok();
}
pub(super) fn stream_body(
    stream: &mut TcpStream,

    file: &mut File,

    cancel: &CancelState,

    progress_tx: &mpsc::Sender<DownloadProgress>,

    mut hasher: Sha256,

    initial_done: u64,

    total: u64,
) -> Result<Sha256, DownloadError> {
    let mut remaining = total
        .checked_sub(initial_done)
        .ok_or(DownloadError::SizeMismatch {
            expected: total,

            actual: initial_done,
        })?;

    let mut done = initial_done;

    report_progress(
        cancel,
        progress_tx,
        DownloadProgress {
            bytes_done: done,
            bytes_total: total,
        },
    );

    let mut buffer = [0u8; 64 * 1024];

    while remaining > 0 {
        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }

        let take = remaining.min(buffer.len() as u64) as usize;

        let count = match stream.read(&mut buffer[..take]) {
            Ok(0) => return Err(DownloadError::EarlyEof),

            Ok(count) => count,

            Err(_e) if cancel.is_cancelled() => return Err(DownloadError::Canceled),

            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                return Err(DownloadError::Timeout);
            }

            Err(e) => return Err(DownloadError::Io(format!("HTTP body read failed: {e}"))),
        };

        if cancel.is_cancelled() {
            return Err(DownloadError::Canceled);
        }

        file.write_all(&buffer[..count])
            .map_err(|e| DownloadError::Io(format!("cannot write .part: {e}")))?;

        file.flush().ok();

        hasher.update(&buffer[..count]);

        remaining -= count as u64;

        done += count as u64;

        report_progress(
            cancel,
            progress_tx,
            DownloadProgress {
                bytes_done: done,
                bytes_total: total,
            },
        );
    }

    Ok(hasher)
}
