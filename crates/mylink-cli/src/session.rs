use crate::queue::InputQueue;
use anyhow::{bail, Context, Result};
use mylink_net::WireChannel;
use mylink_protocol::WireMessage::*;
use tokio::time::{timeout, Duration, Instant};

pub const LIVENESS: Duration = Duration::from_secs(12);
const WRITE_LIMIT: Duration = Duration::from_secs(3);

#[cfg(any(windows, test))]
pub async fn host(
    channel: WireChannel,
    queue: &InputQueue,
    update: impl Fn(mylink_core::DesktopGeometry),
) -> Result<()> {
    let (mut reader, writer) = channel.split();
    // Neither half is cancelled mid-frame unless the entire socket is dropped.
    let receive = async {
        let mut last = 0;
        let mut deadline = Instant::now() + LIVENESS;
        loop {
            match tokio::time::timeout_at(deadline, reader.recv_msg())
                .await
                .context("no Pong for 12s")??
            {
                Pong { seq } if seq > last => {
                    last = seq;
                    deadline = Instant::now() + LIVENESS;
                }
                DisplayUpdate { displays } if !displays.is_empty() => {
                    update(mylink_core::DesktopGeometry::new(displays))
                }
                _ => bail!("unexpected receiver frame"),
            }
        }
    };
    tokio::select! {
        result = receive => result,
        result = send_input(writer, queue) => result,
    }
}

#[cfg(any(windows, test))]
async fn send_input(mut writer: mylink_net::WireWriter, queue: &InputQueue) -> Result<()> {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut seq = 0;
    let mut due = None;
    loop {
        let msg = tokio::select! {
            biased;
            _ = tick.tick() => { seq += 1; Ping { seq } }
            msg = queue.next(due) => msg,
        };
        if matches!(msg, PointerMove { .. }) {
            due = Some(Instant::now() + Duration::from_millis(8));
        }
        timeout(WRITE_LIMIT, writer.send_msg(&msg))
            .await
            .context("host write stalled")??;
    }
}

#[cfg(any(target_os = "macos", test))]
pub async fn receiver(channel: WireChannel, queue: &InputQueue, idle: Duration) -> Result<()> {
    let (mut reader, mut writer) = channel.split();
    let mut active = None;
    let mut latest = 0;
    let mut deadline = Instant::now() + idle;
    loop {
        let msg = tokio::time::timeout_at(deadline, reader.recv_msg())
            .await
            .context("host heartbeat expired")??;
        match msg {
            Ping { seq } => {
                deadline = Instant::now() + idle;
                timeout(WRITE_LIMIT, writer.send_msg(&Pong { seq }))
                    .await
                    .context("Pong write stalled")??;
                continue;
            }
            FocusEnter { epoch, x, y }
                if epoch > latest && active.is_none() && x.is_finite() && y.is_finite() =>
            {
                latest = epoch;
                active = Some(epoch);
            }
            FocusLeave { epoch } if epoch > latest => {
                latest = epoch;
                active = None;
            }
            PointerMove {
                epoch,
                x,
                y,
                dx,
                dy,
            } if active == Some(epoch) && [x, y, dx, dy].iter().all(|n| n.is_finite()) => {}
            Scroll { epoch, dx, dy }
                if active == Some(epoch) && dx.is_finite() && dy.is_finite() => {}
            Key { epoch, .. } | Button { epoch, .. } if active == Some(epoch) => {}
            _ => bail!("invalid input or focus sequence"),
        }
        queue.push(msg)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mylink_net::{connect_to_receiver, ReceiverListener};
    async fn pair() -> (WireChannel, WireChannel) {
        let listener = ReceiverListener::bind(0).unwrap();
        let addr = ([127, 0, 0, 1], listener.local_addr().unwrap().port()).into();
        let (host, mac) = tokio::join!(
            connect_to_receiver(addr, "123456"),
            listener.accept_host("123456", vec![])
        );
        (host.unwrap(), mac.unwrap())
    }
    #[tokio::test]
    async fn silent_host_expires_even_with_open_socket() {
        let (_host, mac) = pair().await;
        let err = receiver(mac, &InputQueue::default(), Duration::from_millis(60))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("heartbeat"));
    }
    #[tokio::test]
    async fn live_session_preserves_focus_and_rejects_late_input() {
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::default();
        tx.push(FocusEnter {
            epoch: 1,
            x: 1.,
            y: 2.,
        })
        .unwrap();
        tx.push(FocusLeave { epoch: 2 }).unwrap();
        tx.push(Scroll {
            epoch: 1,
            dx: 0.,
            dy: 1.,
        })
        .unwrap();
        tokio::select! {
            e=host(client,&tx,|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS)=>assert!(e.unwrap_err().to_string().contains("focus")),
            _=tokio::time::sleep(Duration::from_secs(2))=>panic!("stalled"),
        }
        assert!(matches!(rx.next(None).await, FocusEnter { .. }));
        assert!(matches!(rx.next(None).await, FocusLeave { .. }));
    }

    // Exercise both production session loops without installing hooks or posting events.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "real-time TLS heartbeat soak test"]
    async fn heartbeat_soak() {
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::default();
        let exercise = async {
            tx.push(FocusEnter {
                epoch: 1,
                x: 0.,
                y: 0.,
            })
            .unwrap();
            assert!(matches!(rx.next(None).await, FocusEnter { .. }));
            let mut tick = tokio::time::interval(Duration::from_millis(2));
            for x in 1..=2500 {
                tick.tick().await;
                tx.push(PointerMove {
                    epoch: 1,
                    x: x as f64,
                    y: 0.,
                    dx: 1.,
                    dy: 0.,
                })
                .unwrap();
            }
            tokio::time::sleep(Duration::from_secs(14)).await;
            assert_eq!(
                rx.next(None).await,
                PointerMove {
                    epoch: 1,
                    x: 2500.,
                    y: 0.,
                    dx: 2500.,
                    dy: 0.
                }
            );
            tx.push(FocusLeave { epoch: 2 }).unwrap();
            assert_eq!(rx.next(None).await, FocusLeave { epoch: 2 });
        };
        tokio::select! {
            e=host(client,&tx,|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS)=>panic!("{e:?}"),
            _=exercise=>(),
            _=tokio::time::sleep(Duration::from_secs(25))=>panic!("stalled"),
        }
    }
}
