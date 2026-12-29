//! D-Bus connection setup shared by AT-SPI and the desktop portal.
use std::{io, time::Duration};
use zbus::{blocking::Connection, connection::Builder};

// A method timeout starts too late for authentication. Drop the unfinished
// operation and its socket or pipe when the startup deadline expires.
pub(crate) fn with_timeout<T, E: From<io::Error>>(
    timeout: Duration,
    operation: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    async_io::block_on(futures_lite::future::or(operation, async {
        async_io::Timer::after(timeout).await;
        Err(io::Error::new(io::ErrorKind::TimedOut, "D-Bus startup timed out").into())
    }))
}

pub(crate) fn connect(builder: Builder<'_>, timeout: Duration) -> zbus::Result<Connection> {
    with_timeout(timeout, builder.method_timeout(timeout).build()).map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn silent_peer_cannot_block_authentication() {
        let (socket, _silent) = UnixStream::pair().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = connect(Builder::async_io_unix_stream(socket), Duration::from_millis(100));
            let _ = tx.send(result);
        });
        let err = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("authentication stalled")
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
    }
}
