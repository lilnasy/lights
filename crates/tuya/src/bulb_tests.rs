//! [`crate::bulb::BulbTask`] end to end against the fake bulb: sessions,
//! wrong keys, moves, and when a want counts as settled.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use lights_domain::{Brightness, LightState};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::time::timeout;

use crate::dps;
use crate::fake_bulb::{
    LOCAL_KEY, LOCALHOST, RANGE, WARM, accept, connected, listen, start, wait_for, want,
};
use crate::frame::Command;

const OFF: LightState = LightState { on: false, ..WARM };
const DIM: LightState = LightState {
    brightness: Brightness::MIN,
    ..WARM
};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[tokio::test]
async fn reports_state_and_settles_only_on_the_bulbs_report() {
    let (listener, port) = listen().await;
    let (mut hub, _seen) = start(port);
    let mut peer = connected(&listener, &mut hub).await;
    let seen = wait_for(&mut hub, |o| o.online).await;
    assert_eq!(seen.address, Some(LOCALHOST));
    assert_eq!((seen.note, seen.settled), (None, 0));

    hub.want.send_replace(Some(want(OFF, 1, secs(0))));
    let sent = peer.expect_control().await;
    assert_eq!(
        Value::Object(sent.clone()),
        Value::Object(dps::command(&OFF, RANGE))
    );
    peer.write(Command::CONTROL, b"").await; // the bulb's ack proves nothing either
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(hub.observed.borrow().settled, 0, "written is not settled");

    peer.push(&sent).await;
    let seen = wait_for(&mut hub, |o| o.settled == 1).await;
    assert_eq!(seen.state, Some(OFF));
}

#[tokio::test]
async fn a_want_written_into_a_dying_session_is_abandoned_once_stale() {
    let (listener, port) = listen().await;
    let (mut hub, _seen) = start(port);
    let mut peer = connected(&listener, &mut hub).await;
    // Decided 26 s ago: fresh enough to send, stale within seconds.
    hub.want.send_replace(Some(want(OFF, 1, secs(26))));
    peer.expect_control().await;
    // The bulb vanishes before reporting; reconnects are refused.
    drop(peer);
    drop(listener);
    let seen = wait_for(&mut hub, |o| o.settled == 1).await;
    assert_eq!(
        seen.state,
        Some(WARM),
        "the hub falls back to the real state"
    );
    assert!(
        seen.note
            .is_some_and(|note| note.contains("abandoned want #1"))
    );
}

#[tokio::test]
async fn superseded_and_stale_wants_settle_without_being_confirmed() {
    let (listener, port) = listen().await;
    let (mut hub, _seen) = start(port);
    let mut peer = connected(&listener, &mut hub).await;

    hub.want.send_replace(Some(want(OFF, 1, secs(0))));
    peer.expect_control().await;
    hub.want.send_replace(Some(want(DIM, 2, secs(0))));
    wait_for(&mut hub, |o| o.settled == 1).await;
    let dim = peer.expect_control().await;
    assert_eq!(
        Value::Object(dim.clone()),
        Value::Object(dps::command(&DIM, RANGE))
    );

    // A want decided an hour ago is settled without ever being sent: the
    // next control frame the bulb sees is generation 4's.
    hub.want.send_replace(Some(want(OFF, 3, secs(3600))));
    wait_for(&mut hub, |o| o.settled == 3).await;
    hub.want.send_replace(Some(want(WARM, 4, secs(0))));
    let warm = peer.expect_control().await;
    assert_eq!(
        Value::Object(warm.clone()),
        Value::Object(dps::command(&WARM, RANGE))
    );
    peer.push(&warm).await;
    wait_for(&mut hub, |o| o.settled == 4 && o.state == Some(WARM)).await;
}

#[tokio::test]
async fn reports_a_wrong_key_then_retries() {
    let (listener, port) = listen().await;
    let (mut hub, _seen) = start(port);
    // A bulb with another key cannot open the client's frames and can only
    // answer under its own key, which the client must refuse.
    let mut impostor = accept(&listener, *b"another-key-16b!").await;
    impostor.read_raw().await;
    impostor.write(Command::SESSION_RESPONSE, &[0; 48]).await;
    let seen = wait_for(&mut hub, |o| {
        o.note.as_deref().is_some_and(|n| n.contains("wrong key"))
    })
    .await;
    assert!(!seen.online);
    assert_eq!(seen.state, None);
    // The client comes back after the first backoff step.
    let mut retry = timeout(secs(5), accept(&listener, LOCAL_KEY))
        .await
        .unwrap();
    retry.accept_handshake().await;
    wait_for(&mut hub, |o| o.online && o.note.is_none()).await;
}

#[tokio::test]
async fn follows_the_bulb_to_a_new_address() {
    let (first, port) = listen().await;
    let (mut hub, seen) = start(port);
    let mut old = accept(&first, LOCAL_KEY).await;
    old.accept_handshake().await;
    wait_for(&mut hub, |o| o.online).await;
    // The same port on another loopback address stands in for a new lease.
    let moved = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    let Ok(second) = TcpListener::bind((moved, port)).await else {
        return; // this host routes only 127.0.0.1: nothing to test
    };
    seen.send_replace(Some(moved));
    let mut new = timeout(secs(5), accept(&second, LOCAL_KEY)).await.unwrap();
    new.accept_handshake().await;
    wait_for(&mut hub, |o| o.address == Some(moved) && o.online).await;
}
