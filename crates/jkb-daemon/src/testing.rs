//! Test helpers shared by this crate's unit tests and jkb-cli's tests (the `testing` feature, which
//! only test builds enable).

use std::net::SocketAddr;

/// A loopback port held for a test's whole run: a socket bound to `127.0.0.1:0` with
/// `SO_REUSEADDR`, never listening, held until dropped.
///
/// **Why it exists.** A test that binds port 0 and drops the listener to learn a free number leaves
/// that port free until it uses it. Another test's `bind(0)`, or the local port of any outgoing
/// connect, can take it in between: a `jkb serve` child started on it then fails `AddrInUse`, and
/// a probe of a "closed" port can reach someone else's listener. A held port is never free.
///
/// **What it allows.** A connect to it is refused (`ECONNREFUSED`), as for a port nobody holds, so
/// it serves as a closed port. A bind without `SO_REUSEADDR` is refused `AddrInUse`, so nothing
/// else takes it. On Linux a second `SO_REUSEADDR` socket may bind and listen on the same address
/// while this one is not listening, and tokio's `TcpListener::bind` — the one `jkb serve` uses —
/// sets `SO_REUSEADDR` on Unix, so a `jkb serve` started on [`HeldPort::port`] binds it, and binds
/// it again after a restart. macOS and the BSDs need `SO_REUSEPORT` on both sockets for that, so a
/// test that starts a daemon on a held port runs on Linux only; as a closed port it works anywhere.
/// `a_jkb_serve_binds_a_held_port_and_rebinds_it_after_a_shutdown` below pins the Linux rule.
///
/// The socket is created close-on-exec, so no child process inherits it.
#[derive(Debug)]
pub struct HeldPort {
    /// Kept only to hold the port.
    _socket: tokio::net::TcpSocket,
    addr: SocketAddr,
}

impl HeldPort {
    /// Bind `127.0.0.1:0` with `SO_REUSEADDR`, never listening. Needs no tokio runtime.
    ///
    /// # Errors
    /// Creating, configuring or binding the socket, or reading its address.
    pub fn new() -> std::io::Result<Self> {
        let socket = tokio::net::TcpSocket::new_v4()?;
        socket.set_reuseaddr(true)?;
        socket.bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
        let addr = socket.local_addr()?;
        Ok(Self {
            _socket: socket,
            addr,
        })
    }

    /// The held address, `127.0.0.1:<port>`.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The held port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }
}

#[cfg(test)]
mod tests {
    use super::HeldPort;

    /// A held port refuses a connect, as a port nobody holds does, and keeps a plain bind off it.
    #[test]
    fn a_held_port_refuses_connects_and_is_taken() {
        let held = HeldPort::new().unwrap();
        assert!(held.addr().ip().is_loopback());
        assert_ne!(held.port(), 0);
        let connect = std::net::TcpStream::connect(held.addr()).unwrap_err();
        assert_eq!(
            connect.kind(),
            std::io::ErrorKind::ConnectionRefused,
            "{connect}"
        );
        let plain = tokio::net::TcpSocket::new_v4().unwrap();
        let bind = plain.bind(held.addr()).unwrap_err();
        assert_eq!(bind.kind(), std::io::ErrorKind::AddrInUse, "{bind}");
    }

    /// `jkb serve`'s own bind path ([`crate::server::spawn`], tokio's `TcpListener::bind`) binds a
    /// held port, and binds it again after a shutdown, while the port stays held throughout. Fails
    /// `AddrInUse` if tokio stopped setting `SO_REUSEADDR` or the kernel's rule changed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_jkb_serve_binds_a_held_port_and_rebinds_it_after_a_shutdown() {
        use jkb_api::{Backend as _, Request};
        let dir = tempfile::tempdir().unwrap();
        let db = jkb_core::Db::open(dir.path().join("jkb.db")).unwrap();
        let token = dir.path().join("daemon/token");
        let held = HeldPort::new().unwrap();
        let cfg = crate::server::ServeConfig::new(held.addr(), token.clone());
        let base = format!("http://{}", held.addr());
        for start in ["first", "second"] {
            let daemon = crate::server::spawn(db.clone(), &cfg)
                .unwrap_or_else(|e| panic!("the {start} daemon binds the held port: {e}"));
            assert_eq!(daemon.addr, held.addr());
            crate::client::RemoteBackend::new(&base, token.clone())
                .unwrap()
                .call(Request::MqInspect {})
                .unwrap_or_else(|e| panic!("the {start} daemon answers: {e:?}"));
            daemon.shutdown().unwrap();
        }
        let plain = tokio::net::TcpSocket::new_v4().unwrap();
        assert_eq!(
            plain.bind(held.addr()).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse,
            "still held after both daemons"
        );
    }
}
