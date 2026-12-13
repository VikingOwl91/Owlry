use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::ipc::{ProviderDesc, Request, Response, ResultItem};

/// Maximum allowed size for a single IPC response line (4 MiB).
/// Larger than the request limit because responses carry result sets.
const MAX_RESPONSE_SIZE: usize = 4_194_304;

/// Read a newline-terminated line from `reader` without allocating beyond `max` bytes.
fn read_bounded_line(reader: &mut BufReader<UnixStream>, max: usize) -> io::Result<Option<String>> {
    let mut buf: Vec<u8> = Vec::with_capacity(4096);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
            };
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("response too large (exceeded {} bytes)", max),
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        let len = available.len();
        if buf.len() + len > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("response too large (exceeded {} bytes)", max),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
}

/// IPC client that connects to the owlryd daemon Unix socket
/// and provides typed methods for all IPC operations.
pub struct CoreClient {
    path: PathBuf,
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl CoreClient {
    /// Connect to a running daemon at the given socket path.
    ///
    /// Sets a 5-second read timeout so the client doesn't hang indefinitely
    /// if the daemon stops responding.
    pub fn connect(socket_path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        crate::ipc_auth::ensure_same_uid(&stream)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self {
            path: socket_path.to_path_buf(),
            stream,
            reader,
        })
    }

    /// Try connecting to the daemon. If the socket isn't available, attempt
    /// to start the daemon via systemd and retry with exponential backoff.
    ///
    /// Backoff schedule: 100ms, 200ms, 400ms.
    pub fn connect_or_start() -> io::Result<Self> {
        let path = Self::socket_path()?;

        // First attempt: just try connecting. Only a missing or refusing
        // socket justifies starting the service; an authentication failure or
        // a malformed socket path is reported to the caller.
        match Self::connect(&path) {
            Ok(client) => return Ok(client),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) => {}
            Err(e) => return Err(e),
        }

        // Socket not available — try to start the daemon.
        let status = std::process::Command::new("systemctl")
            .args(["--user", "start", "owlry.service"])
            .status()
            .map_err(|e| {
                io::Error::other(format!("failed to start owlry.service via systemd: {e}"))
            })?;

        if !status.success() {
            return Err(io::Error::other(format!(
                "systemctl --user start owlry.service exited with status {}",
                status
            )));
        }

        // Retry with exponential backoff.
        let delays = [100, 200, 400];
        for (i, ms) in delays.iter().enumerate() {
            std::thread::sleep(Duration::from_millis(*ms));
            match Self::connect(&path) {
                Ok(client) => return Ok(client),
                Err(e) if i == delays.len() - 1 => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        format!("daemon started but socket not available after retries: {e}"),
                    ));
                }
                Err(_) => continue,
            }
        }

        unreachable!()
    }

    /// Default socket path: `$XDG_RUNTIME_DIR/owlry/owlry.sock`.
    ///
    /// Delegates to `crate::paths::socket_path()` to keep a single
    /// source of truth.
    pub fn socket_path() -> io::Result<PathBuf> {
        crate::paths::socket_path()
    }

    /// Send a search query and return matching results.
    ///
    /// `prefix` (when `Some`) narrows the daemon-side search to a single
    /// provider — typically the `prefix` field from
    /// [`crate::filter::ProviderFilter::parse_query`]. Pass `None` for the
    /// unrestricted case (the daemon falls back to `modes` or accept-all).
    pub fn query(
        &mut self,
        text: &str,
        modes: Option<Vec<String>>,
        prefix: Option<String>,
    ) -> io::Result<Vec<ResultItem>> {
        match self.round_trip(&Request::Query {
            text: text.to_string(),
            modes,
            prefix,
        })? {
            Response::Results { items } => Ok(items),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to Query: {other:?}"),
            )),
        }
    }

    /// Record a launch event for frecency tracking.
    pub fn launch(&mut self, item_id: &str, provider: &str) -> io::Result<()> {
        match self.round_trip(&Request::Launch {
            item_id: item_id.to_string(),
            provider: provider.to_string(),
        })? {
            Response::Ack => Ok(()),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to Launch: {other:?}"),
            )),
        }
    }

    /// List all available providers from the daemon.
    pub fn providers(&mut self) -> io::Result<Vec<ProviderDesc>> {
        match self.round_trip(&Request::Providers)? {
            Response::Providers { list } => Ok(list),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to Providers: {other:?}"),
            )),
        }
    }

    /// Refresh all static providers, or one provider identified by its id.
    pub fn refresh(&mut self, provider: Option<&str>) -> io::Result<()> {
        match self.round_trip(&Request::Refresh {
            provider: provider.map(str::to_string),
        })? {
            Response::Ack => Ok(()),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to Refresh: {other:?}"),
            )),
        }
    }

    /// Toggle the launcher window visibility.
    pub fn toggle(&mut self) -> io::Result<()> {
        match self.round_trip(&Request::Toggle)? {
            Response::Ack => Ok(()),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to Toggle: {other:?}"),
            )),
        }
    }

    /// Execute a plugin action command (e.g., "POMODORO:start").
    /// Returns Ok(true) if the plugin handled the action, Ok(false) if not.
    pub fn plugin_action(&mut self, command: &str) -> io::Result<bool> {
        match self.round_trip(&Request::PluginAction {
            command: command.to_string(),
        })? {
            Response::Ack => Ok(true),
            Response::Error { .. } => Ok(false),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to PluginAction: {other:?}"),
            )),
        }
    }

    /// Query a plugin's submenu actions.
    pub fn submenu(&mut self, plugin_id: &str, data: &str) -> io::Result<Vec<ResultItem>> {
        match self.round_trip(&Request::Submenu {
            plugin_id: plugin_id.to_string(),
            data: data.to_string(),
        })? {
            Response::SubmenuItems { items } => Ok(items),
            Response::Error { message } => Err(io::Error::other(message)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected response to Submenu: {other:?}"),
            )),
        }
    }

    // =========================================================================
    // Internal helpers
    // =========================================================================

    /// Send `request` and read the reply. The daemon closes a connection
    /// that has been idle for 30 seconds (`server.rs`, `handle_client`), so
    /// a window left open that long finds its socket closed: then this
    /// connects again and sends once more. Only a send that failed is
    /// retried: that request never reached the daemon, so a launch is never
    /// recorded twice.
    fn round_trip(&mut self, request: &Request) -> io::Result<Response> {
        if let Err(e) = self.send(request) {
            if !matches!(
                e.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::NotConnected
            ) {
                return Err(e);
            }
            *self = Self::connect(&self.path)?;
            self.send(request)?;
        }
        let reply = self.receive();
        if reply.is_err() {
            // A reply that timed out may still come, and one cut short or
            // too large leaves the rest of its line: the next request would
            // read either as its own. Closing the socket makes that
            // request's send fail, and the retry above connects afresh.
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        reply
    }

    fn send(&mut self, request: &Request) -> io::Result<()> {
        let mut line = serde_json::to_string(request)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        line.push('\n');
        // One write: a send that fails has then sent nothing the daemon would
        // act on, which round_trip's retry relies on.
        self.stream.write_all(line.as_bytes())
    }

    fn receive(&mut self) -> io::Result<Response> {
        let line = match read_bounded_line(&mut self.reader, MAX_RESPONSE_SIZE)? {
            Some(l) => l,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "daemon closed the connection",
                ));
            }
        };
        serde_json::from_str(line.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Spawn a mock server that accepts one connection, captures the request,
    /// and replies with the given canned response. Returns the socket path and
    /// a Receiver that will yield the request line after the test sends.
    fn mock_server_capturing(response: Response) -> (PathBuf, std::sync::mpsc::Receiver<String>) {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("owlry-test-{}-{}", std::process::id(), n));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("test.sock");
        let _ = std::fs::remove_file(&sock);

        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        let sock_clone = sock.clone();
        let (tx, rx) = std::sync::mpsc::channel();

        thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let _ = tx.send(line);
            let mut json = serde_json::to_string(&response).unwrap();
            json.push('\n');
            writer.write_all(json.as_bytes()).unwrap();
            writer.flush().unwrap();
            let _ = std::fs::remove_file(&sock_clone);
            let _ = std::fs::remove_dir(dir);
        });

        (sock, rx)
    }

    /// Spawn a mock server that accepts one connection, reads one request,
    /// and replies with the given canned response. Each call gets a unique
    /// socket path to avoid collisions when tests run in parallel.
    fn mock_server(response: Response) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("owlry-test-{}-{}", std::process::id(), n));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("test.sock");
        let _ = std::fs::remove_file(&sock);

        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        let sock_clone = sock.clone();

        thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;

            // Read one request line (we don't care about contents).
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");

            // Send canned response.
            let mut json = serde_json::to_string(&response).unwrap();
            json.push('\n');
            writer.write_all(json.as_bytes()).unwrap();
            writer.flush().unwrap();

            // Clean up socket after test.
            let _ = std::fs::remove_file(&sock_clone);
            let _ = std::fs::remove_dir(dir);
        });

        sock
    }

    #[test]
    fn connect_and_query_returns_results() {
        let canned = Response::Results {
            items: vec![ResultItem {
                id: "firefox".into(),
                title: "Firefox".into(),
                description: "Web Browser".into(),
                icon: "firefox".into(),
                provider: "app".into(),
                score: 100,
                command: Some("firefox".into()),
                terminal: false,
                activation: crate::providers::ItemActivation::Launch,
                tags: vec![],
                source: crate::providers::ItemSource::Core,
            }],
        };

        let sock = mock_server(canned);
        // Give the listener thread a moment to start.
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        let results = client.query("fire", None, None).expect("query");

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "firefox");
        assert_eq!(results[0].title, "Firefox");
        assert_eq!(results[0].score, 100);
    }

    #[test]
    fn query_sends_prefix_field_in_request() {
        let canned = Response::Results { items: vec![] };
        let (sock, rx) = mock_server_capturing(canned);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        let _ = client
            .query("foo", None, Some("smoke".into()))
            .expect("query");

        let request_line = rx.recv_timeout(Duration::from_secs(2)).expect("captured");
        let parsed: serde_json::Value = serde_json::from_str(&request_line).expect("parse json");
        assert_eq!(parsed["type"], "query");
        assert_eq!(parsed["text"], "foo");
        assert_eq!(
            parsed["prefix"], "smoke",
            "prefix must be present in the request"
        );
    }

    #[test]
    fn query_without_prefix_omits_field_from_request() {
        let canned = Response::Results { items: vec![] };
        let (sock, rx) = mock_server_capturing(canned);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        let _ = client.query("foo", None, None).expect("query");

        let request_line = rx.recv_timeout(Duration::from_secs(2)).expect("captured");
        assert!(
            !request_line.contains("prefix"),
            "prefix field must be omitted when None; got: {}",
            request_line
        );
    }

    /// A socket path no other test uses.
    fn mock_socket() -> (PathBuf, UnixListener) {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("owlry-test-{}-{}", std::process::id(), n));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("test.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind mock socket");
        (sock, listener)
    }

    #[test]
    fn a_connection_the_daemon_closed_is_made_again() {
        let (sock, listener) = mock_socket();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            // The first connection goes idle and the daemon drops it.
            drop(listener.accept().expect("accept"));
            closed_tx.send(()).unwrap();
            let (stream, _) = listener.accept().expect("accept again");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let mut writer = stream;
            writeln!(writer, "{}", serde_json::to_string(&Response::Ack).unwrap()).unwrap();
        });

        let mut client = CoreClient::connect(&sock).expect("connect");
        closed_rx.recv().unwrap();
        client.toggle().expect("toggle after a reconnect");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir(sock.parent().unwrap());
    }

    #[test]
    fn a_request_sent_but_unanswered_is_not_sent_again() {
        let (sock, listener) = mock_socket();
        let (tx, rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(stream)
                .read_line(&mut line)
                .expect("read request");
            // Closed without a reply: the launch may have been recorded.
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(300));
            tx.send(listener.accept().is_ok()).unwrap();
        });

        let mut client = CoreClient::connect(&sock).expect("connect");
        let err = client.launch("firefox", "app").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(!rx.recv().unwrap(), "the launch was sent a second time");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir(sock.parent().unwrap());
    }

    #[test]
    fn a_reply_that_comes_after_the_timeout_is_not_taken_for_the_next() {
        let (sock, listener) = mock_socket();
        thread::spawn(move || {
            // Every request is answered with its own query text as the
            // title; the first one only after the client has given up.
            for (n, stream) in listener.incoming().enumerate() {
                let stream = stream.expect("accept");
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut writer = stream;
                    let mut first = n == 0;
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let Ok(Request::Query { text, .. }) = serde_json::from_str(&line) else {
                            return;
                        };
                        if std::mem::take(&mut first) {
                            thread::sleep(Duration::from_millis(300));
                        }
                        let item = ResultItem {
                            id: text.clone(),
                            title: text,
                            description: String::new(),
                            icon: String::new(),
                            provider: "app".into(),
                            score: 0,
                            command: None,
                            terminal: false,
                            activation: crate::providers::ItemActivation::Launch,
                            tags: vec![],
                            source: crate::providers::ItemSource::Core,
                        };
                        let reply = Response::Results { items: vec![item] };
                        let json = serde_json::to_string(&reply).unwrap();
                        if writeln!(writer, "{json}").is_err() {
                            return;
                        }
                        line.clear();
                    }
                });
            }
        });

        let mut client = CoreClient::connect(&sock).expect("connect");
        client
            .stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let late = client.query("first", None, None).unwrap_err();
        assert!(matches!(
            late.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        // The first reply is on its way back by now.
        thread::sleep(Duration::from_millis(400));
        let results = client.query("second", None, None).expect("second query");
        assert_eq!(results[0].title, "second");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir(sock.parent().unwrap());
    }

    #[test]
    fn toggle_returns_ack() {
        let sock = mock_server(Response::Ack);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        client.toggle().expect("toggle should succeed");
    }

    #[test]
    fn launch_returns_ack() {
        let sock = mock_server(Response::Ack);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        client
            .launch("firefox", "app")
            .expect("launch should succeed");
    }

    #[test]
    fn providers_returns_list() {
        let canned = Response::Providers {
            list: vec![ProviderDesc {
                id: "app".into(),
                name: "Applications".into(),
                prefix: Some(":app".into()),
                icon: "application-x-executable".into(),
                position: "normal".into(),
                tab_label: None,
                search_noun: None,
                kind: "static".into(),
                item_count: None,
                backing_program: None,
            }],
        };

        let sock = mock_server(canned);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        let providers = client.providers().expect("providers");

        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "app");
    }

    #[test]
    fn refresh_without_provider_omits_provider_field() {
        let (sock, rx) = mock_server_capturing(Response::Ack);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        client.refresh(None).expect("refresh");

        let request_line = rx.recv_timeout(Duration::from_secs(2)).expect("captured");
        let parsed: serde_json::Value = serde_json::from_str(&request_line).expect("parse json");
        assert_eq!(parsed["type"], "refresh");
        assert!(parsed.get("provider").is_none());
    }

    #[test]
    fn refresh_sends_provider_id() {
        let (sock, rx) = mock_server_capturing(Response::Ack);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        client.refresh(Some("uuctl")).expect("refresh");

        let request_line = rx.recv_timeout(Duration::from_secs(2)).expect("captured");
        let parsed: serde_json::Value = serde_json::from_str(&request_line).expect("parse json");
        assert_eq!(parsed["type"], "refresh");
        assert_eq!(parsed["provider"], "uuctl");
    }

    #[test]
    fn submenu_returns_items() {
        let canned = Response::SubmenuItems {
            items: vec![ResultItem {
                id: "start".into(),
                title: "Start Service".into(),
                description: String::new(),
                icon: "media-playback-start".into(),
                provider: "systemd".into(),
                score: 0,
                command: Some("systemctl --user start foo".into()),
                terminal: false,
                activation: crate::providers::ItemActivation::Launch,
                tags: vec![],
                source: crate::providers::ItemSource::Core,
            }],
        };

        let sock = mock_server(canned);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        let items = client.submenu("systemd", "foo.service").expect("submenu");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "start");
    }

    #[test]
    fn error_response_is_propagated() {
        let canned = Response::Error {
            message: "something went wrong".into(),
        };

        let sock = mock_server(canned);
        thread::sleep(Duration::from_millis(50));

        let mut client = CoreClient::connect(&sock).expect("connect");
        let err = client.query("test", None, None).unwrap_err();

        let msg = err.to_string();
        assert!(
            msg.contains("something went wrong"),
            "error message should contain the server error, got: {msg}"
        );
    }

    #[test]
    fn socket_path_delegates_to_core() {
        if let Ok(path) = CoreClient::socket_path() {
            assert!(path.ends_with("owlry/owlry.sock"));
        }
    }
}
