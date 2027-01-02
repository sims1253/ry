use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Write};
use std::time::Instant;

const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// A framed JSON-RPC client over arbitrary byte streams, used with
/// `ry_lsp::spawn_with` and in-process pipes or a child's stdio. A reader
/// thread decodes server output, so every receive can carry a deadline.
pub(crate) struct JsonRpcClient {
    incoming: std::sync::mpsc::Receiver<io::Result<Value>>,
    writer: Box<dyn Write + Send>,
    next_id: u64,
}

impl JsonRpcClient {
    pub fn new(
        reader: impl std::io::Read + Send + 'static,
        writer: impl Write + Send + 'static,
    ) -> Self {
        let (sender, incoming) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("json-rpc-client-reader".to_owned())
            .spawn(move || {
                let mut reader = BufReader::new(reader);
                loop {
                    let message = decode_blocking(&mut reader);
                    let failed = message.is_err();
                    if sender.send(message).is_err() || failed {
                        return;
                    }
                }
            })
            .expect("spawn the JSON-RPC reader thread");
        Self {
            incoming,
            writer: Box::new(writer),
            next_id: 1,
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> io::Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))?;
        Ok(id)
    }

    pub fn request_without_params(&mut self, method: &str) -> io::Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        }))?;
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    pub fn send(&mut self, message: &Value) -> io::Result<()> {
        let frame = encode(message)?;
        self.writer.write_all(&frame)?;
        self.writer.flush()
    }

    /// The next message, waiting as long as it takes.
    #[cfg(test)]
    fn receive(&mut self) -> io::Result<Value> {
        self.incoming
            .recv()
            .unwrap_or_else(|_| Err(server_output_closed()))
    }

    /// The next message, or a `TimedOut` error at `deadline`. A message
    /// already decoded is delivered even past the deadline, as tokio's
    /// `timeout_at` did: it shows the server was not idle.
    pub fn receive_deadline(&mut self, deadline: Instant) -> io::Result<Value> {
        let timeout = deadline.saturating_duration_since(Instant::now());
        match self.incoming.recv_timeout(timeout) {
            Ok(message) => message,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "JSON-RPC receive timed out",
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(server_output_closed()),
        }
    }
}

fn server_output_closed() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "server output closed")
}

fn encode(message: &Value) -> io::Result<Vec<u8>> {
    let body = serde_json::to_vec(message).map_err(io::Error::other)?;
    let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    frame.extend_from_slice(&body);
    Ok(frame)
}

fn decode_blocking(reader: &mut impl BufRead) -> io::Result<Value> {
    let mut content_length = None;
    let mut header_bytes = 0;
    loop {
        let mut header = String::new();
        let remaining = MAX_MESSAGE_BYTES - header_bytes;
        let mut limited = std::io::Read::take(&mut *reader, (remaining + 1) as u64);
        let bytes_read = limited.read_line(&mut header)?;
        if bytes_read > remaining {
            return Err(headers_too_large());
        }
        if bytes_read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "server stdout closed",
            ));
        }
        header_bytes += bytes_read;
        if header == "\r\n" || header == "\n" {
            break;
        }
        if let Some(length) = parse_content_length(&header)? {
            content_length = Some(length);
        }
    }
    let length = checked_length(content_length)?;
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn headers_too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("JSON-RPC headers exceed {MAX_MESSAGE_BYTES} bytes"),
    )
}

fn parse_content_length(header: &str) -> io::Result<Option<usize>> {
    let Some((name, value)) = header.trim_end().split_once(':') else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed JSON-RPC header",
        ));
    };
    if !name.eq_ignore_ascii_case("content-length") {
        return Ok(None);
    }
    value
        .trim()
        .parse()
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn checked_length(content_length: Option<usize>) -> io::Result<usize> {
    let length = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;
    if length > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("JSON-RPC message is too large: {length} bytes"),
        ));
    }
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn blocking_decoder_accepts_additional_headers() {
        let bytes = b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 7\r\n\r\n{\"x\":1}";
        let mut reader = BufReader::new(&bytes[..]);
        assert_eq!(decode_blocking(&mut reader).unwrap(), json!({"x": 1}));
    }

    #[test]
    fn decoder_requires_framing_instead_of_accepting_stdout_noise() {
        let bytes = b"log output\nContent-Length: 2\r\n\r\n{}";
        let mut reader = BufReader::new(&bytes[..]);
        assert!(decode_blocking(&mut reader).is_err());
    }

    #[test]
    fn blocking_decoder_rejects_oversized_headers() {
        let bytes = vec![b'x'; MAX_MESSAGE_BYTES + 1];
        let mut reader = BufReader::new(bytes.as_slice());

        let error = decode_blocking(&mut reader).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            error.to_string(),
            format!("JSON-RPC headers exceed {MAX_MESSAGE_BYTES} bytes")
        );
    }

    #[test]
    fn client_receives_framed_messages_and_times_out_when_idle() {
        let message = json!({"jsonrpc": "2.0", "id": 1, "result": "ok"});
        let (reader, mut server) = std::io::pipe().unwrap();
        let mut client = JsonRpcClient::new(reader, std::io::sink());
        server.write_all(&encode(&message).unwrap()).unwrap();

        assert_eq!(client.receive().unwrap(), message);
        let idle = client
            .receive_deadline(Instant::now() + Duration::from_millis(20))
            .unwrap_err();
        assert_eq!(idle.kind(), io::ErrorKind::TimedOut);

        // Once decoded, a message arrives even past the deadline.
        server.write_all(&encode(&message).unwrap()).unwrap();
        let past = Instant::now();
        let give_up = past + Duration::from_secs(10);
        let late = loop {
            match client.receive_deadline(past) {
                Ok(late) => break late,
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                    assert!(
                        Instant::now() < give_up,
                        "the buffered message never arrived"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("{error}"),
            }
        };
        assert_eq!(late, message);
        drop(server);
        let closed = client.receive().unwrap_err();
        assert_eq!(closed.kind(), io::ErrorKind::UnexpectedEof);
    }

    // ── cross-mode subprocess framing ──────────────────────────

    /// the Content-Length header matches the body byte length
    /// exactly, and the header/body separator is the correct CRLFCRLF.
    /// A wrong separator or miscounted length silently truncates or
    /// merges messages across the subprocess boundary.
    #[test]
    fn encoded_frame_has_exact_content_length_and_separator() {
        let message = json!({"jsonrpc": "2.0", "id": 42, "result": "ok"});
        let frame = encode(&message).expect("encode");

        // Search for the CRLFCRLF separator at the byte level to avoid
        // string-escape ambiguity in the test source.
        let separator = b"\r\n\r\n";
        let header_end = frame
            .windows(4)
            .position(|w| w == separator)
            .expect("header separator");
        let header = std::str::from_utf8(&frame[..header_end]).expect("header is ASCII");
        let header = header.trim_end_matches(['\r', '\n']);
        let body = &frame[header_end + separator.len()..];

        assert!(
            header.starts_with("Content-Length: "),
            "frame must start with Content-Length header, got: {header:?}",
        );
        let declared: usize = header["Content-Length: ".len()..]
            .parse()
            .expect("Content-Length is an integer");
        assert_eq!(
            declared,
            body.len(),
            "Content-Length {declared} does not match actual body {} bytes",
            body.len(),
        );

        let decoded: Value = serde_json::from_slice(body).expect("body is valid JSON");
        assert_eq!(decoded, message);
    }

    /// multiple framed messages in one buffer decode in sequence.
    ///
    /// The subprocess can write several JSON-RPC messages back-to-back on
    /// stdout (e.g., a log-message notification followed by a response).
    /// The decoder must handle them one at a time without merging or
    /// skipping.
    #[test]
    fn decoder_handles_multiple_back_to_back_messages() {
        let first =
            json!({"jsonrpc": "2.0", "method": "window/logMessage", "params": {"message": "hi"}});
        let second = json!({"jsonrpc": "2.0", "id": 1, "result": {"serverInfo": {"name": "ry"}}});

        let mut buffer = encode(&first).expect("encode first");
        buffer.extend(encode(&second).expect("encode second"));

        let mut reader = BufReader::new(buffer.as_slice());
        let decoded_first = decode_blocking(&mut reader).expect("decode first");
        let decoded_second = decode_blocking(&mut reader).expect("decode second");
        // After two messages, the buffer should be fully consumed.
        let trailing = decode_blocking(&mut reader);
        assert!(trailing.is_err(), "unexpected third message: {trailing:?}");

        assert_eq!(decoded_first, first);
        assert_eq!(decoded_second, second);
    }
}
