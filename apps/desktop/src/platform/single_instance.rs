//! Single-instance lock and local loopback wake channel so launching a second instance
//! brings the running instance's main window to the foreground.
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    time::Duration,
};

const WAKE_TOKEN: &[u8] = b"CURSOR_BYOK_SHOW\n";

fn instance_file() -> Option<PathBuf> {
    cursor_server::config::managed_data_dir()
        .ok()
        .map(|dir| dir.join("desktop-instance.port"))
}

pub enum InstanceCheck {
    Primary(TcpListener),
    SignaledExisting,
}

/// Checks if another desktop instance is already listening; if so and `notify_show` is true,
/// sends a wake signal so the existing instance opens its main window.
pub fn acquire(notify_show: bool) -> InstanceCheck {
    if let Some(path) = instance_file()
        && let Ok(raw) = fs::read_to_string(&path)
        && let Ok(port) = raw.trim().parse::<u16>()
        && let Ok(mut stream) = TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(250),
        )
    {
        if notify_show {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
            let _ = stream.write_all(WAKE_TOKEN);
            let _ = stream.flush();
        }
        return InstanceCheck::SignaledExisting;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback single-instance socket");
    let _ = listener.set_nonblocking(true);
    if let (Some(path), Ok(addr)) = (instance_file(), listener.local_addr()) {
        let _ = fs::write(path, addr.port().to_string());
    }
    InstanceCheck::Primary(listener)
}

pub fn cleanup_instance_file() {
    if let Some(path) = instance_file() {
        let _ = fs::remove_file(path);
    }
}

pub fn poll_wake_signal(listener: &TcpListener) -> bool {
    let mut woken = false;
    while let Ok((mut stream, _)) = listener.accept() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
        let mut buf = [0_u8; 32];
        if let Ok(n) = stream.read(&mut buf)
            && buf[..n].starts_with(b"CURSOR_BYOK_SHOW")
        {
            woken = true;
        }
    }
    woken
}
