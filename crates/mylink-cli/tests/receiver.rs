#![cfg(target_os = "macos")]

use mylink_net::{WireChannel, connect_to_receiver};
use mylink_protocol::WireMessage;
use std::time::Duration;
use tokio::time::{sleep, timeout};

async fn ping(ch: &mut WireChannel, seq: u64) {
    timeout(Duration::from_secs(2), async {
        ch.send_msg(&WireMessage::Ping { seq }).await.unwrap();
        assert_eq!(ch.recv_msg().await.unwrap(), WireMessage::Pong { seq });
    })
    .await
    .expect("receiver did not respond");
}

// Real receiver, no synthetic keyboard or mouse events. Run explicitly on a Mac
// with a display because this starts discovery and the native input worker.
#[tokio::test]
#[ignore = "requires a macOS desktop; exercises live TCP+TLS receiver"]
async fn receiver_survives_idle_and_session_replacement() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = ([127, 0, 0, 1], port).into();
    let pin = format!("{:06}", rand::random::<u32>() % 1_000_000);
    let dir = std::env::temp_dir().join(format!("mylink-{}", rand::random::<u64>()));
    std::fs::create_dir(&dir).unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_mylink"))
        .args(["receiver", "--port", &port.to_string(), "--pin", &pin])
        .current_dir(&dir)
        .env("RUST_LOG", "info")
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    eprintln!("receiver PID {:?}", child.id());
    sleep(Duration::from_millis(500)).await;
    let mut host = connect_to_receiver(addr, &pin).await.unwrap();
    for seq in 0..5 {
        ping(&mut host, seq).await;
        let next = connect_to_receiver(addr, &pin).await.unwrap();
        // Old session must be closed cleanly by preemption.
        assert!(
            timeout(Duration::from_secs(2), host.recv_msg())
                .await
                .unwrap()
                .is_err()
        );
        host = next;
    }
    // Idle for 12s, then continue pinging cleanly.
    sleep(Duration::from_secs(12)).await;
    for seq in 5..=20 {
        ping(&mut host, seq).await;
        if seq < 20 {
            sleep(Duration::from_secs(1)).await;
        }
    }
    child.kill().await.unwrap();
    let _ = std::fs::remove_file(dir.join("mylink-receiver.log"));
    let _ = std::fs::remove_dir(&dir);
}
