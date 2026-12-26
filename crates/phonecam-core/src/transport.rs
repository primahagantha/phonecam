//! Sockets, and the two rules the shipped C++ learned the hard way.
//!
//! **A read has three outcomes, not two.** `Ok`, `Timeout`, `Closed`. Collapsing
//! a timeout into "closed" caused the worst failure in the old core: the control
//! loop spun at full speed on a 1 s timeout, leaked 39 CLOSE_WAIT sockets and
//! pegged a CPU core, while every log line said the phone was fine.
//!
//! **A write retries on timeout.** A send timeout means the peer is slow, not
//! gone. Returning an error there leaves a half-written frame on the wire and
//! permanently corrupts the peer's framing, because the length prefix has
//! already been sent.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use socket2::{SockRef, TcpKeepalive};

/// Maximum time `write_all` will retry `WouldBlock`/`TimedOut` before declaring
/// the peer dead and closing the socket.
const WRITE_RETRY_DEADLINE: Duration = Duration::from_secs(5);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded `SO_RCVBUF` size (1 MiB) for low-latency video sockets:
/// generous enough for 4K30/1080p60 IDR keyframes while preventing
/// multi-megabyte OS TCP buffering of stale frames.
pub const LOW_LATENCY_VIDEO_RCVBUF_BYTES: usize = 1_048_576;

/// The outcome of a read attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadResult {
    /// `n` bytes were read into the buffer.
    Ok(usize),
    /// The socket is still alive but had nothing to give within the timeout.
    /// **Not** an error, and **not** a disconnection.
    Timeout,
    /// The peer closed, or the socket failed unrecoverably.
    Closed,
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("port {port} is already in use. Another PhoneCam instance may be running.")]
    PortInUse { port: u16 },
    #[error("could not bind {address}: {source}")]
    Bind {
        address: String,
        #[source]
        source: std::io::Error,
    },
    #[error("socket error: {0}")]
    Io(#[from] std::io::Error),
}

/// A TCP connection with the timeout semantics the protocol needs (plaintext or TLS 1.3).
pub struct Connection {
    stream: TcpStream,
    tls: Option<Mutex<rustls::Connection>>,
    /// Set when the peer is known to be gone, so a closed connection is not
    /// re-polled forever.
    closed: AtomicBool,
}

fn configure_tcp_stream(stream: &TcpStream) -> std::io::Result<()> {
    // Disable Nagle on every client and server socket to avoid 40-200 ms
    // Nagle/delayed-ACK stalls on framed control and video traffic.
    stream.set_nodelay(true)?;
    let keepalive = TcpKeepalive::new()
        .with_time(Duration::from_secs(5))
        .with_interval(Duration::from_secs(2));
    let _ = SockRef::from(stream).set_tcp_keepalive(&keepalive);
    Ok(())
}

fn complete_tls_handshake(
    tls: &mut rustls::Connection,
    stream: &TcpStream,
    timeout: Duration,
) -> std::io::Result<()> {
    let prev_read = stream.read_timeout().ok().flatten();
    let prev_write = stream.write_timeout().ok().flatten();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let deadline = Instant::now() + timeout;
    let res = loop {
        while tls.wants_write() {
            match tls.write_tls(&mut (&*stream)) {
                Ok(0) => {
                    break;
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(e) => {
                    let _ = stream.set_read_timeout(prev_read);
                    let _ = stream.set_write_timeout(prev_write);
                    return Err(e);
                }
            }
        }
        let _ = (&*stream).flush();

        if !tls.is_handshaking() {
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "TLS 1.3 handshake timed out",
            ));
        }

        if tls.wants_read() {
            match tls.read_tls(&mut (&*stream)) {
                Ok(0) => {
                    break Err(std::io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "peer closed during TLS 1.3 handshake",
                    ));
                }
                Ok(_) => {
                    if let Err(err) = tls.process_new_packets() {
                        // Best-effort flush of any fatal TLS alert before closing.
                        while tls.wants_write() {
                            if tls.write_tls(&mut (&*stream)).is_err() {
                                break;
                            }
                        }
                        break Err(std::io::Error::new(ErrorKind::InvalidData, err));
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    if Instant::now() >= deadline {
                        break Err(std::io::Error::new(
                            ErrorKind::TimedOut,
                            "TLS 1.3 handshake timed out",
                        ));
                    }
                }
                Err(e) => break Err(e),
            }
        }
    };

    let _ = stream.set_read_timeout(prev_read);
    let _ = stream.set_write_timeout(prev_write);
    res
}

impl Connection {
    pub fn new(stream: TcpStream) -> std::io::Result<Self> {
        configure_tcp_stream(&stream)?;
        Ok(Self {
            stream,
            tls: None,
            closed: AtomicBool::new(false),
        })
    }

    /// Wraps an accepted TCP socket in a TLS 1.3 server session and completes the handshake.
    pub fn new_tls_server(
        stream: TcpStream,
        config: Arc<rustls::ServerConfig>,
    ) -> std::io::Result<Self> {
        configure_tcp_stream(&stream)?;
        let server = rustls::ServerConnection::new(config)
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))?;
        let mut tls = rustls::Connection::Server(server);
        if let Err(err) = complete_tls_handshake(&mut tls, &stream, TLS_HANDSHAKE_TIMEOUT) {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(err);
        }
        Ok(Self {
            stream,
            tls: Some(Mutex::new(tls)),
            closed: AtomicBool::new(false),
        })
    }

    /// Upgrades an accepted plain `Connection` into a TLS 1.3 server connection.
    pub fn into_tls_server(self, config: Arc<rustls::ServerConfig>) -> std::io::Result<Self> {
        if self.tls.is_some() {
            return Ok(self);
        }
        Self::new_tls_server(self.stream, config)
    }

    /// Wraps a connected client TCP socket in a TLS 1.3 session and completes the handshake.
    pub fn new_tls_client(
        stream: TcpStream,
        config: Arc<rustls::ClientConfig>,
        server_name: rustls_pki_types::ServerName<'static>,
    ) -> std::io::Result<Self> {
        configure_tcp_stream(&stream)?;
        let client = rustls::ClientConnection::new(config, server_name)
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))?;
        let mut tls = rustls::Connection::Client(client);
        if let Err(err) = complete_tls_handshake(&mut tls, &stream, TLS_HANDSHAKE_TIMEOUT) {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(err);
        }
        Ok(Self {
            stream,
            tls: Some(Mutex::new(tls)),
            closed: AtomicBool::new(false),
        })
    }

    pub fn is_tls(&self) -> bool {
        self.tls.is_some()
    }

    /// Tunes the socket for low-latency live video reception.
    ///
    /// Enforces `TCP_NODELAY = true` and bounds `SO_RCVBUF` to 1 MiB
    /// ([`LOW_LATENCY_VIDEO_RCVBUF_BYTES`]) so 4K30/1080p60 IDR keyframes fit
    /// comfortably while preventing multi-megabyte OS TCP buffering of stale
    /// frames.
    pub fn tune_for_low_latency_video(&self) {
        let sock = SockRef::from(&self.stream);
        let _ = sock.set_tcp_nodelay(true);
        let _ = sock.set_recv_buffer_size(LOW_LATENCY_VIDEO_RCVBUF_BYTES);
    }

    pub fn peer_addr(&self) -> Option<SocketAddr> {
        self.stream.peer_addr().ok()
    }

    /// True when the peer is on this machine, which is the only source trusted
    /// for auth mode 0.
    pub fn is_loopback(&self) -> bool {
        match self.peer_addr() {
            Some(addr) => addr.ip().is_loopback(),
            None => false,
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.stream.set_write_timeout(timeout)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// One read attempt, mapping the OS error classes to the three outcomes.
    pub fn read_some(&self, buf: &mut [u8]) -> ReadResult {
        if self.is_closed() {
            return ReadResult::Closed;
        }
        if let Some(ref tls_mutex) = self.tls {
            let mut tls = tls_mutex.lock();
            loop {
                match tls.reader().read(buf) {
                    Ok(0) => {
                        self.closed.store(true, Ordering::Relaxed);
                        return ReadResult::Closed;
                    }
                    Ok(n) => return ReadResult::Ok(n),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        match tls.read_tls(&mut (&self.stream)) {
                            Ok(0) => {
                                self.closed.store(true, Ordering::Relaxed);
                                return ReadResult::Closed;
                            }
                            Ok(_) => {
                                if tls.process_new_packets().is_err() {
                                    drop(tls);
                                    self.close();
                                    return ReadResult::Closed;
                                }
                                while tls.wants_write() {
                                    if tls.write_tls(&mut (&self.stream)).is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(e) => match e.kind() {
                                ErrorKind::WouldBlock
                                | ErrorKind::TimedOut
                                | ErrorKind::Interrupted => return ReadResult::Timeout,
                                _ => {
                                    self.closed.store(true, Ordering::Relaxed);
                                    return ReadResult::Closed;
                                }
                            },
                        }
                    }
                    Err(_) => {
                        self.closed.store(true, Ordering::Relaxed);
                        return ReadResult::Closed;
                    }
                }
            }
        }

        let mut stream = &self.stream;
        match stream.read(buf) {
            Ok(0) => {
                self.closed.store(true, Ordering::Relaxed);
                ReadResult::Closed
            }
            Ok(n) => ReadResult::Ok(n),
            Err(e) => match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                    ReadResult::Timeout
                }
                std::io::ErrorKind::Interrupted => ReadResult::Timeout,
                _ => {
                    self.closed.store(true, Ordering::Relaxed);
                    ReadResult::Closed
                }
            },
        }
    }

    /// Fills `buf` completely, or reports why it could not.
    ///
    /// A timeout before any byte arrives is `Timeout`. A timeout after one or
    /// more bytes have already been consumed (`filled > 0`) closes the socket
    /// and returns `Closed` so partially consumed frames never desynchronise the
    /// stream.
    pub fn read_exact(&self, buf: &mut [u8]) -> ReadResult {
        let mut filled = 0usize;
        while filled < buf.len() {
            match self.read_some(&mut buf[filled..]) {
                ReadResult::Ok(0) => return ReadResult::Closed,
                ReadResult::Ok(n) => filled += n,
                ReadResult::Timeout => {
                    if filled == 0 {
                        return ReadResult::Timeout;
                    }
                    // Partially read: bytes were already consumed from the TCP
                    // stream, so returning Timeout would discard them and corrupt
                    // framing on the next read.
                    self.close();
                    return ReadResult::Closed;
                }
                ReadResult::Closed => return ReadResult::Closed,
            }
        }
        ReadResult::Ok(filled)
    }

    /// Writes a whole frame, retrying on transient send timeouts up to
    /// [`WRITE_RETRY_DEADLINE`].
    ///
    /// Returns false (and closes the connection) when the peer is gone or the
    /// send deadline expires.
    pub fn write_all(&self, data: &[u8]) -> bool {
        self.write_all_with_deadline(data, WRITE_RETRY_DEADLINE)
    }

    fn write_all_with_deadline(&self, mut data: &[u8], max_retry: Duration) -> bool {
        if self.is_closed() {
            return false;
        }
        let deadline = Instant::now() + max_retry;
        if let Some(ref tls_mutex) = self.tls {
            let mut tls = tls_mutex.lock();
            if tls.writer().write_all(data).is_err() {
                drop(tls);
                self.close();
                return false;
            }
            while tls.wants_write() {
                match tls.write_tls(&mut (&self.stream)) {
                    Ok(0) => {
                        drop(tls);
                        self.close();
                        return false;
                    }
                    Ok(_) => {}
                    Err(e) => match e.kind() {
                        ErrorKind::WouldBlock | ErrorKind::TimedOut => {
                            if Instant::now() >= deadline {
                                drop(tls);
                                self.close();
                                return false;
                            }
                            if e.kind() == ErrorKind::WouldBlock {
                                drop(tls);
                                std::thread::sleep(Duration::from_millis(5));
                                tls = tls_mutex.lock();
                            }
                        }
                        ErrorKind::Interrupted => continue,
                        _ => {
                            drop(tls);
                            self.close();
                            return false;
                        }
                    },
                }
            }
            let _ = (&self.stream).flush();
            return true;
        }

        let mut stream = &self.stream;
        while !data.is_empty() {
            match stream.write(data) {
                Ok(0) => {
                    self.close();
                    return false;
                }
                Ok(n) => data = &data[n..],
                Err(e) => match e.kind() {
                    // A slow peer is not immediately a gone peer, but a half-open
                    // Wi-Fi drop must not hang the control loop forever.
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                        if Instant::now() >= deadline {
                            self.close();
                            return false;
                        }
                        if e.kind() == std::io::ErrorKind::WouldBlock {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    std::io::ErrorKind::Interrupted => continue,
                    _ => {
                        self.closed.store(true, Ordering::Relaxed);
                        return false;
                    }
                },
            }
        }
        let _ = stream.flush();
        true
    }

    /// Reports whether data is already waiting, without consuming it.
    ///
    /// Used to drain a backlog: if a newer frame is already in the socket buffer,
    /// the one in hand is stale, and decoding it in order would make the picture
    /// fall further behind.
    pub fn peek(&self, buf: &mut [u8]) -> ReadResult {
        if self.is_closed() {
            return ReadResult::Closed;
        }
        // A one-byte peek is enough to know something is there.
        if buf.is_empty() {
            return ReadResult::Timeout;
        }
        let mut one = [0u8; 1];
        match self.stream.peek(&mut one) {
            Ok(0) => {
                self.closed.store(true, Ordering::Relaxed);
                ReadResult::Closed
            }
            Ok(n) => ReadResult::Ok(n),
            Err(e) => match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                    ReadResult::Timeout
                }
                std::io::ErrorKind::Interrupted => ReadResult::Timeout,
                _ => {
                    self.closed.store(true, Ordering::Relaxed);
                    ReadResult::Closed
                }
            },
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("peer", &self.peer_addr())
            .field("closed", &self.is_closed())
            .finish()
    }
}

/// A TCP listener that can be stopped from another thread.
pub struct Listener {
    inner: TcpListener,
    running: Arc<AtomicBool>,
    port: u16,
}

impl Listener {
    pub fn bind(port: u16) -> Result<Self, TransportError> {
        Self::bind_address("0.0.0.0", port)
    }

    pub fn loopback() -> Result<Self, TransportError> {
        Self::bind_address("127.0.0.1", 0)
    }

    fn bind_address(host: &str, port: u16) -> Result<Self, TransportError> {
        let inner = TcpListener::bind((host, port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                TransportError::PortInUse { port }
            } else {
                TransportError::Bind {
                    address: format!("{host}:{port}"),
                    source: e,
                }
            }
        })?;
        inner.set_nonblocking(false)?;
        // The bound port, not the requested one: binding 0 asks the OS to choose,
        // and reporting 0 back would leave the caller advertising a port nothing
        // is listening on.
        let port = inner.local_addr().map(|addr| addr.port()).unwrap_or(port);
        Ok(Self {
            inner,
            running: Arc::new(AtomicBool::new(true)),
            port,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn running_flag(&self) -> Arc<AtomicBool> {
        self.running.clone()
    }

    /// Blocks until a connection arrives or the listener is stopped.
    pub fn accept(&self) -> Option<Connection> {
        if !self.running.load(Ordering::Relaxed) {
            return None;
        }
        match self.inner.accept() {
            Ok((stream, _addr)) => Connection::new(stream).ok(),
            Err(_) => None,
        }
    }

    /// Blocks until a TLS 1.3 connection arrives and completes its handshake,
    /// or returns `None` if stopped / handshake fails.
    pub fn accept_tls(&self, config: &Arc<rustls::ServerConfig>) -> Option<Connection> {
        if !self.running.load(Ordering::Relaxed) {
            return None;
        }
        match self.inner.accept() {
            Ok((stream, _addr)) => Connection::new_tls_server(stream, config.clone()).ok(),
            Err(_) => None,
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

/// A UDP socket for discovery.
///
/// One socket on `0.0.0.0:48720` receives on every interface, and a probe is
/// answered **unicast to the sender's own port** â€” a phone that binds its
/// listener to 48720 and sends from an ephemeral socket will never see a reply
/// addressed to the discovery port.
pub struct DiscoverySocket {
    socket: UdpSocket,
}

impl DiscoverySocket {
    pub fn bind(port: u16) -> Result<Self, TransportError> {
        let socket = UdpSocket::bind(("0.0.0.0", port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                TransportError::PortInUse { port }
            } else {
                TransportError::Bind {
                    address: format!("0.0.0.0:{port}"),
                    source: e,
                }
            }
        })?;
        socket.set_read_timeout(Some(Duration::from_millis(500)))?;
        socket.set_broadcast(true)?;
        Ok(Self { socket })
    }

    /// Receives one datagram. `None` means the timeout elapsed, not a failure.
    pub fn recv(&self) -> Option<(Vec<u8>, SocketAddr)> {
        let mut buf = vec![0u8; 4096];
        match self.socket.recv_from(&mut buf) {
            Ok((n, addr)) => {
                buf.truncate(n);
                Some((buf, addr))
            }
            Err(_) => None,
        }
    }

    /// Sends to a specific peer â€” the unicast probe reply.
    pub fn send_to(&self, data: &[u8], addr: SocketAddr) -> bool {
        self.socket.send_to(data, addr).is_ok()
    }

    /// Broadcasts to the limited broadcast address and to each interface's
    /// directed broadcast, so a phone on a different subnet of a multi-homed PC
    /// still hears the beacon.
    pub fn broadcast(&self, data: &[u8], port: u16, directed: &[std::net::Ipv4Addr]) -> usize {
        let mut sent = 0;
        let limited = SocketAddr::from(([255, 255, 255, 255], port));
        if self.socket.send_to(data, limited).is_ok() {
            sent += 1;
        }
        for addr in directed {
            let target = SocketAddr::from((*addr, port));
            if self.socket.send_to(data, target).is_ok() {
                sent += 1;
            }
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_timeout_is_not_a_disconnection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();

        let conn = Connection::new(server_stream).unwrap();
        conn.set_read_timeout(Some(Duration::from_millis(60)))
            .unwrap();

        // Nothing was written: this must be Timeout, and the connection must
        // still be usable. Treating it as Closed is the documented bug.
        let mut buf = [0u8; 8];
        assert_eq!(conn.read_some(&mut buf), ReadResult::Timeout);
        assert!(!conn.is_closed(), "a timeout must not mark the peer gone");

        // And it still works afterwards.
        let mut writer = &client;
        writer.write_all(b"hello").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        match conn.read_some(&mut buf) {
            ReadResult::Ok(n) => assert_eq!(&buf[..n], b"hello"),
            other => panic!("expected the data after a timeout, got {other:?}"),
        }
    }

    #[test]
    fn a_closed_peer_reads_as_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let conn = Connection::new(server_stream).unwrap();
        conn.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();

        drop(client);
        std::thread::sleep(Duration::from_millis(50));
        let mut buf = [0u8; 8];
        assert_eq!(conn.read_some(&mut buf), ReadResult::Closed);
        assert!(conn.is_closed());
    }

    #[test]
    fn read_exact_fills_the_whole_buffer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let conn = Connection::new(server_stream).unwrap();
        conn.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        client.write_all(b"0123456789").unwrap();
        let mut buf = [0u8; 10];
        assert_eq!(conn.read_exact(&mut buf), ReadResult::Ok(10));
        assert_eq!(&buf, b"0123456789");
    }

    #[test]
    fn read_exact_closes_on_a_partial_frame_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let conn = Connection::new(server_stream).unwrap();
        conn.set_read_timeout(Some(Duration::from_millis(80)))
            .unwrap();

        // Half a frame arrives, then the peer goes quiet.
        client.write_all(b"01234").unwrap();
        let mut buf = [0u8; 10];
        assert_eq!(
            conn.read_exact(&mut buf),
            ReadResult::Closed,
            "a partial read timeout must close the stream rather than discard consumed bytes"
        );
        assert!(conn.is_closed());
    }

    #[test]
    fn write_all_stops_after_retry_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        server_stream.set_nonblocking(true).unwrap();
        let conn = Connection::new(server_stream).unwrap();

        // Fill the OS send buffer until non-blocking writes stall with WouldBlock,
        // then verify the bounded deadline returns false and closes the connection.
        let chunk = vec![0xABu8; 256 * 1024];
        let mut hit_deadline = false;
        for _ in 0..128 {
            if !conn.write_all_with_deadline(&chunk, Duration::from_millis(30)) {
                hit_deadline = true;
                break;
            }
        }
        assert!(
            hit_deadline,
            "write_all must fail once the deadline expires"
        );
        assert!(conn.is_closed());
    }

    #[test]
    fn write_then_read_round_trips() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let conn = Connection::new(server_stream).unwrap();
        conn.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        assert!(conn.write_all(b"ping"));
        let mut reader = client;
        reader
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let mut buf = [0u8; 4];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"ping");
    }

    #[test]
    fn loopback_peer_is_recognised() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let conn = Connection::new(server_stream).unwrap();
        assert!(conn.is_loopback());
    }

    #[test]
    fn a_second_bind_on_the_same_port_is_named_clearly() {
        let listener = Listener::bind(0).unwrap();
        let port = listener.inner.local_addr().unwrap().port();
        match Listener::bind(port) {
            Err(TransportError::PortInUse { .. }) => {}
            Err(other) => panic!("expected PortInUse, got {other:?}"),
            Ok(_) => panic!("expected PortInUse, but the second bind succeeded"),
        }
    }

    #[test]
    fn discovery_socket_round_trips_a_datagram() {
        let a = DiscoverySocket::bind(0).unwrap();
        let b = DiscoverySocket::bind(0).unwrap();
        // The socket is bound to 0.0.0.0, which is not a valid destination, so
        // the port is paired with a real loopback address here.
        let b_port = b.socket.local_addr().unwrap().port();
        let b_addr = SocketAddr::from(([127, 0, 0, 1], b_port));
        assert!(a.send_to(b"beacon", b_addr));
        let (data, _from) = b.recv().expect("datagram should arrive");
        assert_eq!(data, b"beacon");
    }

    #[test]
    fn connection_new_enables_tcp_nodelay_for_client_and_server() {
        let listener = Listener::bind(0).unwrap();
        let port = listener.port();
        let client_stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let server_conn = listener.accept().expect("server should accept");
        let client_conn = Connection::new(client_stream).unwrap();

        assert!(
            client_conn.stream.nodelay().unwrap(),
            "client Connection::new must enable TCP_NODELAY"
        );
        assert!(
            server_conn.stream.nodelay().unwrap(),
            "server Connection::new must enable TCP_NODELAY"
        );
    }

    #[test]
    fn tune_for_low_latency_video_enforces_nodelay_and_bounded_rcvbuf() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        let conn = Connection::new(server_stream).unwrap();

        // Explicitly disable TCP_NODELAY first so we prove tune_for_low_latency_video re-enables it.
        conn.stream.set_nodelay(false).unwrap();
        assert!(!conn.stream.nodelay().unwrap());

        conn.tune_for_low_latency_video();

        let sock = SockRef::from(&conn.stream);
        assert!(
            sock.tcp_nodelay().unwrap(),
            "tune_for_low_latency_video must enforce TCP_NODELAY"
        );
        let rcvbuf = sock.recv_buffer_size().unwrap();
        #[cfg(windows)]
        assert_eq!(
            rcvbuf, LOW_LATENCY_VIDEO_RCVBUF_BYTES,
            "Windows SO_RCVBUF should match 1 MiB"
        );
        #[cfg(not(windows))]
        assert!(
            rcvbuf >= LOW_LATENCY_VIDEO_RCVBUF_BYTES
                && rcvbuf <= LOW_LATENCY_VIDEO_RCVBUF_BYTES * 2,
            "SO_RCVBUF should be bounded around 1 MiB, got {rcvbuf}"
        );
    }

    #[test]
    fn tls13_connection_round_trips_and_rejects_wrong_fingerprint() {
        let identity = crate::tls::TlsIdentity::generate().unwrap();
        let server_cfg = identity.server_config().unwrap();
        let client_cfg = crate::tls::pinned_client_config(identity.cert_sha256()).unwrap();

        let listener = Listener::bind(0).unwrap();
        let port = listener.port();

        let srv_cfg = server_cfg.clone();
        let server_handle = std::thread::spawn(move || {
            let conn = listener.accept_tls(&srv_cfg).expect("TLS accept");
            assert!(conn.is_tls());
            conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut buf = [0u8; 11];
            assert_eq!(conn.read_exact(&mut buf), ReadResult::Ok(11));
            assert_eq!(&buf, b"hello-tls13");
            assert!(conn.write_all(b"pong-tls13"));
        });

        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let server_name = rustls_pki_types::ServerName::try_from("phonecam.local").unwrap();
        let client = Connection::new_tls_client(stream, client_cfg, server_name).unwrap();
        assert!(client.is_tls());
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert!(client.write_all(b"hello-tls13"));
        let mut reply = [0u8; 10];
        assert_eq!(client.read_exact(&mut reply), ReadResult::Ok(10));
        assert_eq!(&reply, b"pong-tls13");
        server_handle.join().unwrap();

        // Wrong SHA-256 fingerprint must reject the TLS 1.3 handshake.
        let bad_client_cfg = crate::tls::pinned_client_config(&"0".repeat(64)).unwrap();
        let listener2 = Listener::bind(0).unwrap();
        let port2 = listener2.port();
        let srv_cfg2 = server_cfg;
        let server_handle2 = std::thread::spawn(move || {
            assert!(listener2.accept_tls(&srv_cfg2).is_none());
        });
        let stream2 = TcpStream::connect(("127.0.0.1", port2)).unwrap();
        let server_name2 = rustls_pki_types::ServerName::try_from("phonecam.local").unwrap();
        assert!(Connection::new_tls_client(stream2, bad_client_cfg, server_name2).is_err());
        server_handle2.join().unwrap();
    }
}
