//! A private bus for the opt-in D-Bus startup tests. No desktop services.
use futures_lite::io::{AsyncBufReadExt, BufReader};
use std::io;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use zbus::connection::Builder;

pub(crate) struct TestBus {
    daemon: Child,
    address: String,
}

impl TestBus {
    pub(crate) fn start() -> Self {
        Self::start_with(
            Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address=1"]),
            Duration::from_secs(5),
        )
        .unwrap()
    }

    fn start_with(command: &mut Command, timeout: Duration) -> io::Result<Self> {
        let mut bus = Self {
            daemon: command.stdout(Stdio::piped()).spawn()?,
            address: String::new(),
        };
        let mut reader = BufReader::new(async_io::Async::new(bus.daemon.stdout.take().unwrap())?);
        crate::bus::with_timeout(timeout, reader.read_line(&mut bus.address))?;
        if bus.address.trim().is_empty() {
            return Err(io::Error::other("missing D-Bus address"));
        }
        Ok(bus)
    }

    pub(crate) fn connection(&self) -> Builder<'static> {
        Builder::address(self.address.trim()).unwrap()
    }

    pub(crate) fn connect(&self) -> zbus::blocking::Connection {
        crate::bus::connect(self.connection(), Duration::from_secs(10)).unwrap()
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

#[test]
fn silent_daemon_cannot_block_address_discovery() {
    let err = TestBus::start_with(Command::new("sleep").arg("2"), Duration::from_millis(100))
        .err()
        .unwrap();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}
