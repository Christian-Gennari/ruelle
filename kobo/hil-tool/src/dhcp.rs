//! One-client DHCP server for the USB network link. Kobo firmware has no DHCP
//! server, and the computer needs an address without admin rights. The offer
//! has no router and no DNS, so the computer keeps its normal internet route.

use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::io::AsRawFd;

const MAGIC: [u8; 4] = [99, 130, 83, 99];
const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const INFORM: u8 = 8;

fn option(packet: &[u8], wanted: u8) -> Option<&[u8]> {
    let mut rest = packet.get(240..)?;
    while let [code, tail @ ..] = rest {
        match *code {
            0 => rest = tail,
            255 => return None,
            code => {
                let len = usize::from(*tail.first()?);
                let value = tail.get(1..1 + len)?;
                if code == wanted {
                    return Some(value);
                }
                rest = &tail[1 + len..];
            }
        }
    }
    None
}

/// Builds the answer to one DHCP request, or `None` when it needs no answer.
pub fn reply(packet: &[u8], server: Ipv4Addr, client: Ipv4Addr) -> Option<Vec<u8>> {
    if packet.len() < 240 || packet[0] != 1 || packet[236..240] != MAGIC {
        return None;
    }
    if option(packet, 54).is_some_and(|id| id != server.octets()) {
        return None;
    }
    let kind = match *option(packet, 53)?.first()? {
        DISCOVER => OFFER,
        REQUEST => {
            // The wanted address is in option 50, or in ciaddr on a renewal.
            let wanted = option(packet, 50).unwrap_or(&packet[12..16]);
            if wanted == client.octets() {
                ACK
            } else {
                NAK
            }
        }
        INFORM => ACK,
        _ => return None,
    };

    let mut out = vec![0u8; 240];
    out[0] = 2;
    out[1..3].copy_from_slice(&packet[1..3]);
    out[4..8].copy_from_slice(&packet[4..8]);
    out[10..12].copy_from_slice(&packet[10..12]);
    if kind != NAK {
        out[16..20].copy_from_slice(&client.octets());
    }
    out[20..24].copy_from_slice(&server.octets());
    out[28..44].copy_from_slice(&packet[28..44]);
    out[236..240].copy_from_slice(&MAGIC);
    out.extend([53, 1, kind, 54, 4]);
    out.extend(server.octets());
    if kind != NAK {
        out.extend([51, 4]);
        out.extend(86_400u32.to_be_bytes());
        out.extend([1, 4, 255, 255, 255, 0]);
    }
    out.push(255);
    out.resize(out.len().max(300), 0);
    Some(out)
}

/// Serves `client` on `iface` until the process is killed.
pub fn serve(iface: &str, server: Ipv4Addr, client: Ipv4Addr) -> Result<(), String> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 67)).map_err(|e| format!("bind: {e}"))?;
    // SAFETY: the pointer and length describe `iface`, which outlives the call.
    let rc = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            iface.as_ptr().cast(),
            iface.len() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(format!(
            "bind to {iface}: {}",
            std::io::Error::last_os_error()
        ));
    }
    socket
        .set_broadcast(true)
        .map_err(|e| format!("broadcast: {e}"))?;
    let mut buf = [0u8; 1500];
    loop {
        let (len, _) = socket
            .recv_from(&mut buf)
            .map_err(|e| format!("receive: {e}"))?;
        if let Some(answer) = reply(&buf[..len], server, client) {
            if let Err(e) = socket.send_to(&answer, (Ipv4Addr::BROADCAST, 68)) {
                eprintln!("dhcp: send: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: Ipv4Addr = Ipv4Addr::new(192, 168, 7, 2);
    const CLIENT: Ipv4Addr = Ipv4Addr::new(192, 168, 7, 1);

    fn request(options: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8; 240];
        p[0] = 1;
        p[4..8].copy_from_slice(&[1, 2, 3, 4]);
        p[236..240].copy_from_slice(&MAGIC);
        p.extend(options);
        p.push(255);
        p
    }

    #[test]
    fn offers_the_address_without_a_router() {
        let out = reply(&request(&[0, 53, 1, DISCOVER]), SERVER, CLIENT).unwrap();
        assert_eq!(out[4..8], [1, 2, 3, 4]);
        assert_eq!(out[16..20], CLIENT.octets());
        assert_eq!(option(&out, 53), Some(&[OFFER][..]));
        assert_eq!(option(&out, 3), None);
    }

    #[test]
    fn acknowledges_only_its_own_address() {
        let ok = request(&[53, 1, REQUEST, 50, 4, 192, 168, 7, 1]);
        let out = reply(&ok, SERVER, CLIENT).unwrap();
        assert_eq!(option(&out, 53), Some(&[ACK][..]));
        let other = request(&[53, 1, REQUEST, 50, 4, 10, 0, 0, 9]);
        let out = reply(&other, SERVER, CLIENT).unwrap();
        assert_eq!(option(&out, 53), Some(&[NAK][..]));
    }

    #[test]
    fn ignores_broken_packets_and_other_servers() {
        assert_eq!(reply(&[1; 20], SERVER, CLIENT), None);
        assert_eq!(reply(&request(&[53, 9, 1]), SERVER, CLIENT), None);
        let other = request(&[53, 1, REQUEST, 54, 4, 10, 0, 0, 1]);
        assert_eq!(reply(&other, SERVER, CLIENT), None);
    }
}
