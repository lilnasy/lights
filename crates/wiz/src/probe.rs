//! A one-off `getPilot` for diagnostics, on its own ephemeral socket so it
//! works next to a running driver.

use std::io;
use std::net::SocketAddr;

use tokio::net::UdpSocket;
use tokio::time::{self, Instant};

use crate::Pilot;
use crate::attempts::Attempts;
use crate::driver::unspecified;
use crate::inbound::{self, Kind};
use crate::mapping::Report;
use crate::outbound::GET_PILOT;

/// Ask `bulb` for its light, retrying like the driver does.
pub(crate) async fn get_pilot(bulb: SocketAddr) -> io::Result<Pilot> {
    let socket = UdpSocket::bind(unspecified(bulb)).await?;
    let mut attempts = Attempts::new(Instant::now().into_std());
    let mut buffer = vec![0u8; 4096];
    loop {
        let now = Instant::now().into_std();
        if attempts.expired(now) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no answer from {bulb}"),
            ));
        }
        if attempts.send_due(now) {
            socket.send_to(GET_PILOT, bulb).await?;
        }
        let wake = Instant::from_std(attempts.next_wake());
        let Ok(received) = time::timeout_at(wake, socket.recv_from(&mut buffer)).await else {
            continue;
        };
        let (length, from) = received?;
        if from.ip() == bulb.ip()
            && let Some(result) = answer(buffer.get(..length).unwrap_or_default())
        {
            return result;
        }
    }
}

/// A bulb's datagram as the answer to `getPilot`; `None` for anything else.
fn answer(datagram: &[u8]) -> Option<io::Result<Pilot>> {
    let message = inbound::parse(datagram)?;
    match message.kind {
        Kind::Pilot(fields) => Some(match message.mac {
            Some(mac) => Ok(Pilot {
                mac,
                state: Report::from_pilot(&fields).state(None),
                rssi: fields.rssi.map(|rssi| rssi as i32),
            }),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "getPilot reply without a MAC",
            )),
        }),
        Kind::Refused { reason, .. } => {
            Some(Err(io::Error::other(format!("bulb refused: {reason}"))))
        }
        Kind::Hello { .. } | Kind::Applied => None,
    }
}

#[cfg(test)]
mod tests {
    //! Against a fake bulb on loopback that answers like pywizlight's
    //! `tests/fake_bulb.py`; nothing leaves the machine.
    use super::*;
    use lights_domain::{Brightness, Color, Hue, Saturation};

    const REPLY: &[u8] = br#"{"method":"getPilot","env":"pro","result":{"mac":"ABCABCABCABC","rssi":-62,"src":"udp","state":false,"sceneId":0,"r":255,"g":127,"b":0,"c":0,"w":0,"temp":0,"dimming":13}}"#;

    /// A bulb on loopback that ignores the first `deaf_for` requests and
    /// answers the rest with `reply`.
    async fn fake_bulb(deaf_for: usize, reply: &'static [u8]) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        tokio::spawn(serve(socket, deaf_for, reply));
        address
    }

    async fn serve(socket: UdpSocket, deaf_for: usize, reply: &'static [u8]) {
        let mut buffer = [0u8; 512];
        for request in 0.. {
            let (length, from) = socket.recv_from(&mut buffer).await.unwrap();
            assert_eq!(&buffer[..length], GET_PILOT);
            if request >= deaf_for {
                socket.send_to(reply, from).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn reads_a_bulb_even_after_lost_datagrams() {
        let bulb = fake_bulb(2, REPLY).await;
        let pilot = get_pilot(bulb).await.unwrap();
        assert_eq!(pilot.mac, "abcabcabcabc".parse().unwrap());
        assert_eq!(pilot.rssi, Some(-62));
        assert!(!pilot.state.on);
        assert_eq!(pilot.state.brightness, Brightness::new(13).unwrap());
        let orange = Color::Hs {
            hue: Hue::new(30).unwrap(),
            saturation: Saturation::new(100).unwrap(),
        };
        assert_eq!(pilot.state.color, orange);
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_after_the_window() {
        let bulb = fake_bulb(usize::MAX, REPLY).await;
        let error = get_pilot(bulb).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn other_messages_are_not_answers() {
        let applied = br#"{"method":"setPilot","env":"pro","result":{"success":true}}"#;
        assert!(answer(applied).is_none());
        let refused = br#"{"method":"getPilot","env":"pro","error":{"code":-32601,"message":"Method not found"}}"#;
        assert!(answer(refused).unwrap().is_err());
        let anonymous = br#"{"method":"getPilot","env":"pro","result":{"state":true}}"#;
        assert_eq!(
            answer(anonymous).unwrap().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
