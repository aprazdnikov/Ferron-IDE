use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    thread,
    time::Duration,
};

use nix::unistd::getuid;
use release_channel::ReleaseChannel;

const LOCALHOST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(10);
const RECEIVE_TIMEOUT: Duration = Duration::from_millis(35);
const SEND_TIMEOUT: Duration = Duration::from_millis(20);
const USER_BLOCK: u16 = 100;

fn address() -> SocketAddr {
    let channel = match *release_channel::RELEASE_CHANNEL {
        ReleaseChannel::Dev => 0,
        ReleaseChannel::Preview => 1,
        ReleaseChannel::Stable => 2,
        ReleaseChannel::Nightly => 3,
    };
    let port = instance_port(getuid().as_raw(), channel);
    SocketAddr::V4(SocketAddrV4::new(LOCALHOST, port))
}

fn instance_port(uid: u32, channel: u16) -> u16 {
    const BASE: u16 = 33737;
    const ZED_BASE: u16 = 43737;
    let port_for = |base: u16, index: u16| {
        let start = base + index * USER_BLOCK;
        start + (uid % u32::from(u16::MAX - start)) as u16
    };
    let port = port_for(BASE, channel);
    // Each channel wraps at a different UID. Keep the first Ferron claimant
    // unless Zed owns the port, then use a range below both original ranges.
    if (0..4).any(|index| port_for(ZED_BASE, index) == port)
        || (0..channel).any(|index| port_for(BASE, index) == port)
    {
        return 20000 + (uid % 3000) as u16 * 4 + channel;
    }
    port
}

fn instance_handshake() -> &'static str {
    release_channel::RELEASE_CHANNEL.app_id()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsOnlyInstance {
    Yes,
    No,
}

pub fn ensure_only_instance() -> IsOnlyInstance {
    if check_got_handshake() {
        return IsOnlyInstance::No;
    }

    let listener = match TcpListener::bind(address()) {
        Ok(listener) => listener,

        Err(err) => {
            log::warn!("Error binding to single instance port: {err}");
            if check_got_handshake() {
                return IsOnlyInstance::No;
            }

            // Avoid failing to start when some other application by chance already has
            // a claim on the port. This is sub-par as any other instance that gets launched
            // will be unable to communicate with this instance and will duplicate
            log::warn!("Backup handshake request failed, continuing without handshake");
            return IsOnlyInstance::Yes;
        }
    };

    thread::Builder::new()
        .name("EnsureSingleton".to_string())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(_) => return,
                };

                _ = stream.set_nodelay(true);
                _ = stream.set_read_timeout(Some(SEND_TIMEOUT));
                _ = stream.write_all(instance_handshake().as_bytes());
            }
        })
        .unwrap();

    IsOnlyInstance::Yes
}

fn check_got_handshake() -> bool {
    match TcpStream::connect_timeout(&address(), CONNECT_TIMEOUT) {
        Ok(mut stream) => {
            let mut buf = vec![0u8; instance_handshake().len()];

            stream.set_read_timeout(Some(RECEIVE_TIMEOUT)).unwrap();
            if let Err(err) = stream.read_exact(&mut buf) {
                log::warn!("Connected to single instance port but failed to read: {err}");
                return false;
            }

            if buf == instance_handshake().as_bytes() {
                log::info!("Got instance handshake");
                return true;
            }

            log::warn!("Got wrong instance handshake value");
            false
        }

        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::instance_port;

    #[test]
    fn port_selection_preserves_uncontested_ports() {
        let ports = |uid| [0, 1, 2, 3].map(|channel| instance_port(uid, channel));
        assert_eq!(ports(501), [34238, 34338, 34438, 34538]);
        assert_eq!(ports(38_364_480), [49829, 21921, 38445, 65451]);
        let shared_uid = 31798 * 31698 - 1;
        let [dev, preview, ..] = ports(shared_uid);
        assert_eq!(dev, 65534);
        assert_ne!(dev, preview);
    }
}
