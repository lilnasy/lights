//! In-process integration: the real server over TCP with a fake backend,
//! a fake pairer and HAP-shaped plaintext frames instead of the cipher.

#[path = "server_harness.rs"]
mod harness;

use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;
use std::time::Duration;

use lights_domain::Lan;
use lights_hap_pairing::{TlvError, refusal};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

use crate::connection::Limits;
use crate::model::{CharId, Value};
use crate::registry::MAX_UNVERIFIED;
use crate::transport::tests::frame;
use crate::{Notification, Stats};
use harness::{A, B, Client, WAIT, loopback, start, start_with, store, txt_value};

#[tokio::test]
async fn startup_bumps_config_number_and_publishes_txt() {
    let mut server = start(store(&[])).await;
    let mut client = Client::connect(&server).await;
    let refused = client.request("GET", "/accessories", b"").await;
    assert_eq!(
        refused.start,
        "HTTP/1.1 470 Connection Authorization Required"
    );
    assert_eq!(refused.json(), json!({"status": -70401}));
    assert_eq!(*server.saves.lock().unwrap(), vec![(8, 0)]);
    let txt = server.txt.borrow_and_update().clone();
    assert_eq!(txt_value(&txt, "c#"), "8");
    assert_eq!(txt_value(&txt, "sf"), "1");
    assert_eq!(txt_value(&txt, "md"), "Test Bridge");
    assert_eq!(server.stats.borrow().connections, 1);
}

#[tokio::test]
async fn pair_setup_then_verify_switches_to_frames() {
    let mut server = start(store(&[])).await;
    let mut client = Client::connect(&server).await;
    assert_eq!(
        client.request("POST", "/identify", b"").await.start,
        "HTTP/1.1 204 No Content"
    );
    assert_eq!(*server.lamp.identified.lock().unwrap(), vec![1]);

    let m6 = client
        .request("POST", "/pair-setup", format!("setup:{A}").as_bytes())
        .await;
    assert_eq!(m6.body, b"M6");
    timeout(WAIT, server.txt.wait_for(|txt| txt_value(txt, "sf") == "0"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.saves.lock().unwrap().last(), Some(&(8, 1)));
    assert_eq!(
        client.request("POST", "/identify", b"").await.json(),
        json!({"status": -70401})
    );

    let mut second = Client::connect(&server).await;
    second.verify(A).await;
    let accessories = second.request("GET", "/accessories", b"").await;
    assert_eq!(accessories.start, "HTTP/1.1 200 OK");
    let on = &accessories.json()["accessories"][0]["services"][0]["characteristics"][0];
    assert_eq!(on["value"], json!(true));
    timeout(
        WAIT,
        server
            .stats
            .wait_for(|s| s.verified == 1 && s.pairings == 1),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn writes_batch_and_events_skip_the_writer() {
    let server = start(store(&[A, B])).await;
    let (mut a, mut b) = (
        Client::connect(&server).await,
        Client::connect(&server).await,
    );
    a.verify(A).await;
    b.verify(B).await;
    let subscribe = json!({"characteristics": [{"aid": 2, "iid": 10, "ev": true}]});
    assert_eq!(
        a.put(subscribe.clone()).await.start,
        "HTTP/1.1 204 No Content"
    );
    assert_eq!(b.put(subscribe).await.start, "HTTP/1.1 204 No Content");

    let both = json!({"characteristics": [
        {"aid": 2, "iid": 10, "value": false},
        {"aid": 2, "iid": 11, "value": 30},
    ]});
    assert_eq!(a.put(both).await.start, "HTTP/1.1 204 No Content");
    let batch = vec![
        (CharId { aid: 2, iid: 10 }, Value::Bool(false)),
        (CharId { aid: 2, iid: 11 }, Value::Int(30)),
    ];
    assert_eq!(*server.lamp.writes.lock().unwrap(), vec![batch]);

    let event = b.next().await.unwrap();
    assert_eq!(event.start, "EVENT/1.0 200 OK");
    assert_eq!(
        event.json(),
        json!({"characteristics": [{"aid": 2, "iid": 10, "value": false}]})
    );
    assert!(
        a.quiet().await,
        "the writer hears nothing about its own write"
    );

    let external = Notification {
        id: CharId { aid: 2, iid: 10 },
        value: Value::Bool(true),
        origin: None,
    };
    server.notify.send(external).await.unwrap();
    for client in [&mut a, &mut b] {
        let event = client.next().await.unwrap();
        assert_eq!(event.json()["characteristics"][0]["value"], json!(true));
    }
}

#[tokio::test]
async fn pipelined_requests_are_answered_in_order_across_the_upgrade() {
    let server = start(store(&[A])).await;
    let mut client = Client::connect(&server).await;
    let verify = format!("verify:{A}");
    let mut bytes = format!(
        "POST /pair-verify HTTP/1.1\r\nContent-Length: {}\r\n\r\n{verify}",
        verify.len()
    )
    .into_bytes();
    bytes.extend(frame(
        b"GET /characteristics?id=2.10 HTTP/1.1\r\n\r\nGET /characteristics?id=2.99 HTTP/1.1\r\n\r\n",
    ));
    client.stream.write_all(&bytes).await.unwrap();

    assert_eq!(client.next().await.unwrap().body, b"M4");
    client.upgrade();
    assert_eq!(
        client.next().await.unwrap().json(),
        json!({"characteristics": [{"aid": 2, "iid": 10, "value": true}]})
    );
    let missing = client.next().await.unwrap();
    assert_eq!(missing.start, "HTTP/1.1 207 Multi-Status");
    assert_eq!(
        missing.json(),
        json!({"characteristics": [{"aid": 2, "iid": 99, "status": -70409}]})
    );
}

#[tokio::test]
async fn removing_pairings_closes_their_connections() {
    let mut server = start(store(&[A, B])).await;
    let (mut a, mut b) = (
        Client::connect(&server).await,
        Client::connect(&server).await,
    );
    a.verify(A).await;
    b.verify(B).await;

    let removed = a
        .request("POST", "/pairings", format!("remove:{B}").as_bytes())
        .await;
    assert_eq!(removed.body, b"M2");
    assert!(b.next().await.is_none(), "B's connection is closed");
    assert_eq!(
        a.request("GET", "/accessories", b"").await.start,
        "HTTP/1.1 200 OK"
    );

    let last = a
        .request("POST", "/pairings", format!("remove:{A}").as_bytes())
        .await;
    assert_eq!(last.body, b"M2", "the response comes before the close");
    assert!(a.next().await.is_none());
    timeout(WAIT, server.txt.wait_for(|txt| txt_value(txt, "sf") == "1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.saves.lock().unwrap().last(), Some(&(8, 0)));
    timeout(
        WAIT,
        server
            .stats
            .wait_for(|s| s.connections == 0 && s.pairings == 0),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn garbage_gets_400_then_close() {
    let server = start(store(&[])).await;
    let mut client = Client::connect(&server).await;
    client.stream.write_all(b"HELLO\r\n\r\n").await.unwrap();
    assert_eq!(
        client.next().await.unwrap().start,
        "HTTP/1.1 400 Bad Request"
    );
    assert!(client.next().await.is_none());
}

#[tokio::test]
async fn a_failed_save_refuses_pair_setup_and_keeps_the_store() {
    let mut server = start(store(&[])).await;
    let mut client = Client::connect(&server).await;
    server.fail_saves.store(true, Ordering::SeqCst);
    let setup = format!("setup:{A}");
    let m6 = client
        .request("POST", "/pair-setup", setup.as_bytes())
        .await;
    assert_eq!(m6.body, refusal(6, TlvError::Unknown));
    let failed = |s: &Stats| s.store_error.as_deref() == Some("disk full");
    timeout(WAIT, server.stats.wait_for(failed))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.stats.borrow().pairings, 0, "the old store stays");
    assert_eq!(txt_value(&server.txt.borrow(), "sf"), "1");

    server.fail_saves.store(false, Ordering::SeqCst);
    let m6 = client
        .request("POST", "/pair-setup", setup.as_bytes())
        .await;
    assert_eq!(m6.body, b"M6");
    let recovered = |s: &Stats| s.store_error.is_none() && s.pairings == 1;
    timeout(WAIT, server.stats.wait_for(recovered))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.saves.lock().unwrap().last(), Some(&(8, 1)));
}

#[tokio::test]
async fn a_failed_save_refuses_pairing_removal_and_keeps_connections() {
    let mut server = start(store(&[A, B])).await;
    let (mut a, mut b) = (
        Client::connect(&server).await,
        Client::connect(&server).await,
    );
    a.verify(A).await;
    b.verify(B).await;
    server.fail_saves.store(true, Ordering::SeqCst);
    let remove = format!("remove:{B}");
    let reply = a.request("POST", "/pairings", remove.as_bytes()).await;
    assert_eq!(reply.body, refusal(2, TlvError::Unknown));
    let failed = |s: &Stats| s.store_error.is_some() && s.pairings == 2;
    timeout(WAIT, server.stats.wait_for(failed))
        .await
        .unwrap()
        .unwrap();
    let still = b.request("GET", "/accessories", b"").await;
    assert_eq!(still.start, "HTTP/1.1 200 OK", "B was not removed");
}

#[tokio::test]
async fn only_one_pair_setup_runs_at_a_time() {
    let mut server = start(store(&[])).await;
    let (mut first, mut second) = (
        Client::connect(&server).await,
        Client::connect(&server).await,
    );
    assert_eq!(
        first.request("POST", "/pair-setup", b"M1").await.body,
        b"M2"
    );
    let busy = second.request("POST", "/pair-setup", b"M1").await;
    assert_eq!(busy.body, refusal(2, TlvError::Busy));

    drop(first);
    let one_left = |s: &Stats| s.connections == 1;
    timeout(WAIT, server.stats.wait_for(one_left))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        second.request("POST", "/pair-setup", b"M1").await.body,
        b"M2"
    );
}

#[tokio::test]
async fn unverified_connections_close_at_the_deadline() {
    let limits = Limits {
        verify_deadline: Duration::from_millis(300),
        ..Limits::default()
    };
    let server = start_with(store(&[A]), limits, loopback()).await;
    let mut stranger = Client::connect(&server).await;
    let mut controller = Client::connect(&server).await;
    controller.verify(A).await;
    assert_eq!(
        stranger
            .request("GET", "/accessories", b"")
            .await
            .body
            .len(),
        17
    );
    assert!(stranger.next().await.is_none(), "closed after 300 ms");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let accessories = controller.request("GET", "/accessories", b"").await;
    assert_eq!(
        accessories.start, "HTTP/1.1 200 OK",
        "verified: no deadline"
    );
}

#[tokio::test]
async fn newcomers_replace_the_oldest_unverified_connection() {
    let server = start(store(&[])).await;
    let mut waiting = Vec::new();
    for _ in 0..=MAX_UNVERIFIED {
        let mut client = Client::connect(&server).await;
        // An answer proves the server has registered this connection.
        client.request("GET", "/accessories", b"").await;
        waiting.push(client);
    }
    assert!(waiting[0].next().await.is_none(), "the oldest made room");
    let second = waiting[1].request("GET", "/accessories", b"").await;
    assert_eq!(
        second.start,
        "HTTP/1.1 470 Connection Authorization Required"
    );
}

#[tokio::test]
async fn too_many_pairing_requests_close_the_connection() {
    let server = start(store(&[A])).await;
    let mut client = Client::connect(&server).await;
    for _ in 0..8 {
        let m4 = client
            .request("POST", "/pair-verify", b"verify:nobody")
            .await;
        assert_eq!(m4.body, b"M4");
    }
    client.send("POST", "/pair-verify", b"verify:nobody").await;
    assert!(
        client.next().await.is_none(),
        "the ninth in a minute closes it"
    );
}

#[tokio::test]
async fn peers_off_the_lan_are_closed_unread_and_counted() {
    let elsewhere = Lan::new(Ipv4Addr::new(192, 0, 2, 0), 24).unwrap();
    let mut server = start_with(store(&[]), Limits::default(), elsewhere).await;
    let mut stranger = Client::connect(&server).await;
    stranger.send("GET", "/accessories", b"").await;
    assert!(stranger.next().await.is_none(), "closed without an answer");
    let counted = |s: &Stats| s.rejected_peers == 1;
    timeout(WAIT, server.stats.wait_for(counted))
        .await
        .unwrap()
        .unwrap();
    let stats = server.stats.borrow().clone();
    assert_eq!(stats.connections, 0, "no slot taken");
    assert_eq!(stats.last_request, None, "nothing reached the router");
}
