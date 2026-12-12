//! The host's LAN address, which its key screen shows as tags and the Frame reads back (docs/pairing.md 3).
//! The address is only where to connect; the key is still the secret and the pairing handshake still
//! gives the host's pinned key. So all that's checked is that it's a private IPv4 address.
//!
//! It also wakes a sleeping host: the host hands over its MAC address at pairing (`mac`), and the
//! Frame sends it a Wake-on-LAN magic packet (`wake`).
use std::net::{Ipv4Addr, UdpSocket};

/// True for RFC 1918's 10/8, 172.16/12 and 192.168/16, and nothing else (not link-local, CGNAT or loopback).
pub fn private_v4(a: [u8; 4]) -> bool {
    Ipv4Addr::from(a).is_private()
}

/// Returns the IPv4 source address of the default route, which is the one a Frame on the LAN would
/// reach this host at. With several routes the kernel picks (its lowest metric wins). A UDP
/// connect sends nothing: it only asks the kernel which address it'd use. None when there's no
/// route, or when that address isn't private (a public one is not something to put on a screen).
pub fn route_source() -> Option<[u8; 4]> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("1.1.1.1:80").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(a) if private_v4(a.octets()) => Some(a.octets()),
        _ => None,
    }
}

/// A MAC address the way `ip` prints it: six lower-case hex pairs joined by ':'. It ends up in
/// trusted-hosts, so anything else is refused, and so is a multicast or broadcast one (the first
/// byte's low bit), which no network card has as its own and would wake something else.
pub fn mac_ok(mac: &str) -> bool {
    mac.len() == 17 && mac.split(':').all(|b| b.len() == 2 && b.chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))) && u8::from_str_radix(&mac[..2], 16).is_ok_and(|b| b & 1 == 0)
}

/// The Wake-on-LAN magic packet for `mac`: six 0xff bytes, then the MAC 16 times.
pub fn magic(mac: &str) -> Option<Vec<u8>> {
    let b: Vec<u8> = mac.split(':').map(|h| u8::from_str_radix(h, 16)).collect::<Result<_, _>>().ok()?;
    mac_ok(mac).then(|| [0xff; 6].into_iter().chain(b.iter().copied().cycle().take(6 * 16)).collect())
}

/// Sends the magic packet to the LAN's broadcast address on port 9 (discard), where a sleeping
/// network card listens for it.
/// shortcut: the limited broadcast goes out the Frame's default route only, so a host on another
/// subnet or behind a router won't hear it; add a directed broadcast if that ever matters.
pub fn wake(mac: &str) -> std::io::Result<()> {
    let packet = magic(mac).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a MAC address"))?;
    let s = UdpSocket::bind("0.0.0.0:0")?;
    s.set_broadcast(true)?;
    s.send_to(&packet, "255.255.255.255:9").map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_means_rfc1918() {
        for a in [[10, 0, 0, 1], [10, 255, 255, 255], [172, 16, 0, 1], [172, 31, 255, 254], [192, 168, 1, 20]] {
            assert!(private_v4(a), "{a:?}");
        }
        for a in [[8, 8, 8, 8], [172, 15, 0, 1], [172, 32, 0, 1], [192, 169, 0, 1], [127, 0, 0, 1], [169, 254, 1, 1], [100, 64, 0, 1], [0, 0, 0, 0], [255, 255, 255, 255], [224, 0, 0, 251]] {
            assert!(!private_v4(a), "{a:?}");
        }
    }

    #[test]
    fn the_route_source_is_private_or_nothing() {
        assert!(route_source().is_none_or(private_v4));
    }

    #[test]
    fn a_magic_packet_is_six_ffs_then_the_mac_16_times() {
        let p = magic("0a:1b:2c:3d:4e:5f").unwrap();
        assert_eq!((p.len(), &p[..6]), (102, &[0xff; 6][..]));
        assert!(p[6..].chunks(6).all(|c| c == [0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f]));
        for bad in ["", "0a:1b:2c:3d:4e", "0A:1B:2C:3D:4E:5F", "0a-1b-2c-3d-4e-5f", "0a:1b:2c:3d:4e:5g", "0a:1b:2c:3d:4e:5f:00", "ff:ff:ff:ff:ff:ff", "01:00:5e:00:00:fb"] {
            assert!(magic(bad).is_none() && !mac_ok(bad), "{bad}");
        }
    }
}
