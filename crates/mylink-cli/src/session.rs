use crate::queue::InputQueue;
use anyhow::{bail, Context, Result};
use mylink_net::WireChannel;
use mylink_protocol::WireMessage::{self, *};
use mylink_protocol::MAX_CLIPBOARD_TEXT_BYTES;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc;
use tokio::time::{timeout, Duration, Instant};

pub const LIVENESS: Duration = Duration::from_secs(12);
const WRITE_LIMIT: Duration = Duration::from_secs(3);

// A validated frame proves forward progress, but must not mask a broken
// reverse path forever. Silence still expires after exactly one idle period.
struct Watchdog {
    idle: Duration,
    heartbeat: Instant,
    last_frame: Instant,
}

impl Watchdog {
    fn new(idle: Duration) -> Self {
        let now = Instant::now();
        Self {
            idle,
            heartbeat: now,
            last_frame: now,
        }
    }

    fn deadline(&self) -> Instant {
        (self.last_frame + self.idle).min(self.heartbeat + self.idle + self.idle / 2)
    }

    async fn read(
        &mut self,
        reader: &mut mylink_net::WireReader,
        label: &str,
    ) -> Result<WireMessage> {
        let deadline = self.deadline();
        // timeout_at alone also accepts an immediately-ready frame after expiry.
        if Instant::now() < deadline {
            if let Ok(result) = tokio::time::timeout_at(deadline, reader.recv_msg()).await {
                let msg = result?;
                self.last_frame = Instant::now();
                return Ok(msg);
            }
        }
        bail!(
            "{label} (heartbeat_ms={}, inbound_idle_ms={})",
            self.heartbeat.elapsed().as_millis(),
            self.last_frame.elapsed().as_millis()
        )
    }
}

fn is_clipboard_frame(msg: &WireMessage) -> bool {
    matches!(
        msg,
        ClipboardText { .. }
            | ClipboardImageStart { .. }
            | ClipboardChunk { .. }
            | ClipboardFinish { .. }
    )
}

#[cfg(any(windows, test))]
pub async fn host(
    channel: WireChannel,
    queue: &InputQueue,
    batch: Duration,
    clip_rx: mpsc::Receiver<WireMessage>,
    update: impl Fn(mylink_core::DesktopGeometry),
    on_clipboard: impl Fn(WireMessage),
) -> Result<()> {
    host_with_preview(channel, queue, batch, clip_rx, update, on_clipboard, |_| {}).await
}

#[cfg(any(windows, test))]
pub async fn host_with_preview(
    channel: WireChannel,
    queue: &InputQueue,
    batch: Duration,
    clip_rx: mpsc::Receiver<WireMessage>,
    update: impl Fn(mylink_core::DesktopGeometry),
    on_clipboard: impl Fn(WireMessage),
    on_preview: impl FnOnce(Vec<u8>),
) -> Result<()> {
    let mut preview = channel.supports_preview.then_some(on_preview);
    let (mut reader, mut writer) = channel.split();
    let acknowledged = AtomicU64::new(0);
    // Neither half is cancelled mid-frame unless the entire socket is dropped.
    let receive = async {
        let mut last = 0;
        let mut watch = Watchdog::new(LIVENESS);
        loop {
            match watch
                .read(&mut reader, "no Pong: heartbeat expired")
                .await?
            {
                Pong { seq } if seq > last => {
                    tracing::debug!("Pong seq={seq}");
                    last = seq;
                    watch.heartbeat = watch.last_frame;
                    acknowledged.store(seq, Ordering::Relaxed);
                }
                DisplayUpdate { displays } if !displays.is_empty() => {
                    update(mylink_core::DesktopGeometry::new(displays))
                }
                ClipboardText { text } => {
                    if text.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                        on_clipboard(ClipboardText { text });
                    }
                }
                msg if is_clipboard_frame(&msg) => on_clipboard(msg),
                WallpaperPreview { jpeg } => {
                    if let Some(deliver) = preview.take() {
                        if !jpeg.is_empty() && jpeg.len() <= mylink_protocol::MAX_WALLPAPER_BYTES {
                            deliver(jpeg);
                        }
                    }
                }
                _ => bail!("unexpected receiver frame"),
            }
        }
    };
    let result = tokio::select! {
        result = receive => result,
        result = send_input(&mut writer, queue, batch, clip_rx, &acknowledged) => result,
    };
    #[cfg(windows)]
    if result.is_err() {
        tracing::warn!("Transport at disconnect: {}", writer.tcp_stats());
    }
    result
}

// One early write after idle, never a train of catch-up packets. If a
// key-up is alone, reserve that opportunity for the next key-down instead.
#[cfg(any(windows, test))]
#[derive(Default)]
struct Pacer {
    earliest: Option<Instant>,
    last_move: Option<Instant>,
    burst_left: u8,
}

#[cfg(any(windows, test))]
impl Pacer {
    fn interval(&mut self, now: Instant, period: Duration, motion: bool) -> Duration {
        if motion && period > Duration::from_millis(16) {
            if self
                .last_move
                .replace(now)
                .is_none_or(|last| now.duration_since(last) > Duration::from_millis(140))
            {
                self.burst_left = 2;
                self.earliest = None;
            }
            if self.burst_left > 0 {
                self.burst_left -= 1;
                return Duration::from_millis(16);
            }
        }
        period
    }

    fn sent(&mut self, now: Instant, period: Duration) -> Instant {
        let floor = now + period.min(Duration::from_millis(16));
        let next = self.earliest.map_or(floor, |due| (due + period).max(floor));
        self.earliest = Some(next);
        next
    }
}

#[cfg(any(windows, test))]
async fn send_input(
    writer: &mut mylink_net::WireWriter,
    queue: &InputQueue,
    batch: Duration,
    mut clip_rx: mpsc::Receiver<WireMessage>,
    acknowledged: &AtomicU64,
) -> Result<()> {
    let mut frames = Vec::new();
    let mut bytes = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut seq = 0;
    let mut due = None;
    let mut pacer = Pacer::default();
    let mut congested = false;
    let mut release_due = None;
    let mut clip_open = true;
    loop {
        // Leave queued clipboard chunks intact while a heartbeat is overdue.
        // The bounded channel backpressures only the clipboard worker.
        let msg = tokio::select! {
            biased;
            _ = tick.tick() => { seq += 1; Ping { seq } }
            msg = queue.next_for_send(due, release_due) => msg,
            clip = clip_rx.recv(), if clip_open && !congested => match clip {
                Some(m) => m,
                None => {
                    clip_open = false;
                    continue;
                }
            },
        };
        let ping = matches!(msg, Ping { .. });
        if is_clipboard_frame(&msg) {
            timeout(WRITE_LIMIT, writer.send_msg(&msg))
                .await
                .context("clipboard write stalled")??;
            continue;
        }
        if batch.is_zero() {
            if matches!(msg, PointerMove { .. }) {
                due = Some(Instant::now() + Duration::from_millis(8));
            }
            timeout(WRITE_LIMIT, writer.send_msg(&msg))
                .await
                .context("host write stalled")??;
        } else {
            // Pace ordinary input. Focus transitions interrupt the wait. While waiting, the queue
            // coalesces adjacent motion but preserves clicks, keys and focus changes.
            frames.clear();
            frames.push(msg);
            queue.drain_into(&mut frames);
            timeout(WRITE_LIMIT, writer.send_batch(&frames, &mut bytes))
                .await
                .context("batch write stalled")??;
        }
        if ping {
            // At least one earlier ping is still outstanding after two seconds.
            let ack = acknowledged.load(Ordering::Relaxed);
            let delayed = seq.saturating_sub(ack) > 1;
            if delayed != congested {
                congested = delayed;
                pacer = Pacer::default();
                tracing::warn!(
                    "Heartbeat pacing changed: congested={delayed} sent={seq} ack={ack}"
                );
            }
            tracing::debug!("Ping flushed seq={seq}");
            #[cfg(windows)]
            tracing::debug!("TCP {}", writer.tcp_stats());
        }
        if !batch.is_zero() {
            let now = Instant::now();
            // A heartbeat alone must not delay the next input.
            if ping && frames.len() == 1 {
                continue;
            }
            let motion = frames.iter().any(|m| matches!(m, PointerMove { .. }));
            let mut period = pacer.interval(now, batch, motion);
            if congested && motion {
                period = period.max(Duration::from_millis(48));
            }
            let next = pacer.sent(now, period);
            // Bound key and click latency without increasing the steady
            // pointer send rate. Keep this future alive across clipboard chunks.
            let action_due = now + batch.min(Duration::from_millis(16));
            release_due = Some(action_due);
            let action = queue.wait_for_action(action_due);
            tokio::pin!(action);
            loop {
                let clip_msg = tokio::select! {
                    biased;
                    _ = queue.wait_for_focus() => {
                        pacer = Pacer::default();
                        break;
                    }
                    _ = &mut action, if action_due < next => {
                        pacer.earliest = None;
                        break;
                    }
                    _ = tokio::time::sleep_until(next) => break,
                    clip = clip_rx.recv(), if clip_open && !congested => match clip {
                        Some(m) => m,
                        None => {
                            clip_open = false;
                            continue;
                        }
                    },
                };
                timeout(WRITE_LIMIT, writer.send_msg(&clip_msg))
                    .await
                    .context("clipboard write stalled")??;
            }
        }
    }
}

#[cfg(any(target_os = "macos", test))]
pub async fn receiver(
    channel: WireChannel,
    queue: &InputQueue,
    idle: Duration,
    mut clip_rx: mpsc::Receiver<WireMessage>,
    on_clipboard: impl Fn(WireMessage),
) -> Result<()> {
    let (mut reader, mut writer) = channel.split();
    let (pong_tx, mut pong_rx) = mpsc::channel::<WireMessage>(16);

    // Split reader and writer into separate futures so `reader.recv_msg()` is never
    // cancelled mid-frame when sending outgoing clipboard updates.
    let receive = async {
        let mut active = None;
        let mut latest = 0;
        let mut watch = Watchdog::new(idle);
        loop {
            let msg = watch.read(&mut reader, "host heartbeat expired").await?;
            match msg {
                Ping { seq } => {
                    watch.heartbeat = watch.last_frame;
                    pong_tx
                        .send(Pong { seq })
                        .await
                        .context("receiver writer channel closed")?;
                    continue;
                }
                ClipboardText { text } => {
                    if text.len() <= MAX_CLIPBOARD_TEXT_BYTES {
                        on_clipboard(ClipboardText { text });
                    }
                    continue;
                }
                msg if is_clipboard_frame(&msg) => {
                    on_clipboard(msg);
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
    };

    let write = async {
        let mut clip_open = true;
        loop {
            let msg = tokio::select! {
                biased;
                pong = pong_rx.recv() => match pong {
                    Some(m) => m,
                    None => return Ok(()),
                },
                clip = clip_rx.recv(), if clip_open => match clip {
                    Some(m) => m,
                    None => {
                        clip_open = false;
                        continue;
                    }
                },
            };
            timeout(WRITE_LIMIT, writer.send_msg(&msg))
                .await
                .context("receiver write stalled")??;
        }
    };

    tokio::select! {
        result = receive => result,
        result = write => result,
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
    fn unused_clip() -> mpsc::Receiver<WireMessage> {
        let (_tx, rx) = mpsc::channel(1);
        rx
    }
    #[tokio::test]
    async fn preview_is_negotiated_and_not_treated_as_clipboard() {
        let listener = ReceiverListener::bind(0).unwrap();
        let addrs = [([127, 0, 0, 1], listener.local_addr().unwrap().port()).into()];
        let (host, mac) = tokio::join!(
            mylink_net::connect_to_addresses(&addrs, "123456"),
            listener.accept_host("123456", vec![])
        );
        let (host, mac) = (host.unwrap(), mac.unwrap());
        assert!(mac.supports_preview && host.supports_preview);
        let (tx, rx) = mpsc::channel(1);
        let (done, received) = tokio::sync::oneshot::channel();
        let out = InputQueue::default();
        let input = InputQueue::default();
        let exercise = async {
            tx.send(WallpaperPreview {
                jpeg: vec![1, 2, 3],
            })
            .await
            .unwrap();
            assert_eq!(
                timeout(Duration::from_secs(2), received)
                    .await
                    .unwrap()
                    .unwrap(),
                vec![1, 2, 3]
            );
        };
        tokio::select! {
            result = host_with_preview(host,&out,Duration::ZERO,unused_clip(),|_|{},|_|panic!("clipboard changed"),|jpeg|done.send(jpeg).unwrap()) => panic!("{result:?}"),
            result = receiver(mac,&input,LIVENESS,rx,|_|{}) => panic!("{result:?}"),
            _ = exercise => {}
        }
    }

    #[test]
    fn data_buys_bounded_grace_but_silence_does_not() {
        let mut w = Watchdog::new(LIVENESS);
        let start = w.heartbeat;
        assert_eq!(w.deadline(), start + LIVENESS);
        w.last_frame = start + Duration::from_secs(2);
        assert_eq!(w.deadline(), start + Duration::from_secs(14));
        w.last_frame = start + Duration::from_secs(17);
        assert_eq!(w.deadline(), start + Duration::from_secs(18));
        w.heartbeat = w.last_frame;
        assert_eq!(w.deadline(), start + Duration::from_secs(29));
    }

    #[tokio::test]
    async fn delayed_heartbeat_survives_active_input_then_silence_expires() {
        let (mut host, mac) = pair().await;
        let queue = InputQueue::default();
        let exercise = async {
            host.send_msg(&FocusEnter {
                epoch: 1,
                x: 0.,
                y: 0.,
            })
            .await
            .unwrap();
            for x in 1..=5 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                host.send_msg(&PointerMove {
                    epoch: 1,
                    x: x as f64,
                    y: 0.,
                    dx: 1.,
                    dy: 0.,
                })
                .await
                .unwrap();
            }
            host.send_msg(&Ping { seq: 1 }).await.unwrap();
            assert_eq!(host.recv_msg().await.unwrap(), Pong { seq: 1 });
            Instant::now()
        };
        let run = receiver(
            mac,
            &queue,
            Duration::from_millis(220),
            unused_clip(),
            |_| {},
        );
        let (result, pong) = timeout(Duration::from_secs(3), async {
            tokio::join!(run, exercise)
        })
        .await
        .unwrap();
        assert!(result.unwrap_err().to_string().contains("heartbeat"));
        assert!(pong.elapsed() >= Duration::from_millis(180));
    }

    #[tokio::test]
    #[ignore = "real-time missed heartbeat and congestion recovery"]
    async fn missing_pong_pauses_clipboard_without_blocking_focus() {
        let (client, mut server) = pair().await;
        let tx = InputQueue::default();
        let (clips, rx) = mpsc::channel(1);
        let exercise = async {
            assert_eq!(server.recv_msg().await.unwrap(), Ping { seq: 1 });
            // Deliberately withhold the first Pong.
            assert_eq!(server.recv_msg().await.unwrap(), Ping { seq: 2 });
            let clip = ClipboardText {
                text: "deferred".into(),
            };
            clips.send(clip.clone()).await.unwrap();
            let enter = FocusEnter {
                epoch: 1,
                x: 0.,
                y: 0.,
            };
            tx.push(enter.clone()).unwrap();
            assert_eq!(server.recv_msg().await.unwrap(), enter);
            server.send_msg(&Pong { seq: 2 }).await.unwrap();
            assert_eq!(server.recv_msg().await.unwrap(), Ping { seq: 3 });
            assert_eq!(server.recv_msg().await.unwrap(), clip);
        };
        tokio::select! {
            e = host(client, &tx, Duration::from_millis(16), rx, |_| {}, |_| {}) => panic!("{e:?}"),
            _ = exercise => (),
            _ = tokio::time::sleep(Duration::from_secs(8)) => panic!("no recovery"),
        }
    }

    #[tokio::test]
    async fn silent_host_expires_even_with_open_socket() {
        let (_host, mac) = pair().await;
        let err = receiver(
            mac,
            &InputQueue::default(),
            Duration::from_millis(60),
            unused_clip(),
            |_| {},
        )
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
            e=host(client,&tx,Duration::ZERO,unused_clip(),|_|{},|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS,unused_clip(),|_|{})=>assert!(e.unwrap_err().to_string().contains("focus")),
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
            e=host(client,&tx,Duration::ZERO,unused_clip(),|_|{},|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS,unused_clip(),|_|{})=>panic!("{e:?}"),
            _=exercise=>(),
            _=tokio::time::sleep(Duration::from_secs(25))=>panic!("stalled"),
        }
    }

    #[tokio::test]
    async fn batched_input_works_with_original_receiver_frames() {
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::default();
        let events = [
            FocusEnter {
                epoch: 1,
                x: 1.,
                y: 2.,
            },
            PointerMove {
                epoch: 1,
                x: 3.,
                y: 2.,
                dx: 2.,
                dy: 0.,
            },
            Button {
                epoch: 1,
                button: mylink_core::MouseButton::Left,
                pressed: true,
            },
            Button {
                epoch: 1,
                button: mylink_core::MouseButton::Left,
                pressed: false,
            },
            FocusLeave { epoch: 2 },
        ];
        for event in &events {
            tx.push(event.clone()).unwrap();
        }
        let check = async {
            for event in events {
                assert_eq!(rx.next(None).await, event);
            }
        };
        tokio::select! {
            e=host(client,&tx,Duration::from_millis(80),unused_clip(),|_|{},|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS,unused_clip(),|_|{})=>panic!("{e:?}"),
            _=check=>(),
            _=tokio::time::sleep(Duration::from_secs(2))=>panic!("stalled"),
        }
    }

    #[tokio::test]
    async fn bidirectional_clipboard_syncs_without_blocking_input() {
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::default();
        let (host_clip_tx, host_clip_rx) = mpsc::channel(8);
        let (mac_clip_tx, mac_clip_rx) = mpsc::channel(8);
        let (got_on_win_tx, mut got_on_win_rx) = mpsc::unbounded_channel();
        let (got_on_mac_tx, mut got_on_mac_rx) = mpsc::unbounded_channel();

        let exercise = async {
            host_clip_tx
                .send(ClipboardText {
                    text: "hello from windows 你好".into(),
                })
                .await
                .unwrap();
            host_clip_tx
                .send(ClipboardImageStart {
                    transfer_id: 7,
                    total_bytes: 4,
                    sha256: [0xAB; 32],
                })
                .await
                .unwrap();
            host_clip_tx
                .send(ClipboardChunk {
                    transfer_id: 7,
                    data: vec![1, 2, 3, 4],
                })
                .await
                .unwrap();
            host_clip_tx
                .send(ClipboardFinish { transfer_id: 7 })
                .await
                .unwrap();

            mac_clip_tx
                .send(ClipboardText {
                    text: "hello from macos 剪切板".into(),
                })
                .await
                .unwrap();
            mac_clip_tx
                .send(ClipboardImageStart {
                    transfer_id: 9,
                    total_bytes: 3,
                    sha256: [0xCD; 32],
                })
                .await
                .unwrap();
            mac_clip_tx
                .send(ClipboardChunk {
                    transfer_id: 9,
                    data: vec![9, 8, 7],
                })
                .await
                .unwrap();
            mac_clip_tx
                .send(ClipboardFinish { transfer_id: 9 })
                .await
                .unwrap();

            tx.push(FocusEnter {
                epoch: 1,
                x: 5.,
                y: 5.,
            })
            .unwrap();
            tx.push(FocusLeave { epoch: 2 }).unwrap();

            assert_eq!(
                got_on_mac_rx.recv().await.unwrap(),
                ClipboardText {
                    text: "hello from windows 你好".into()
                }
            );
            assert!(matches!(
                got_on_mac_rx.recv().await.unwrap(),
                ClipboardImageStart { transfer_id: 7, .. }
            ));
            assert_eq!(
                got_on_mac_rx.recv().await.unwrap(),
                ClipboardChunk {
                    transfer_id: 7,
                    data: vec![1, 2, 3, 4],
                }
            );
            assert_eq!(
                got_on_mac_rx.recv().await.unwrap(),
                ClipboardFinish { transfer_id: 7 }
            );

            assert_eq!(
                got_on_win_rx.recv().await.unwrap(),
                ClipboardText {
                    text: "hello from macos 剪切板".into()
                }
            );
            assert!(matches!(
                got_on_win_rx.recv().await.unwrap(),
                ClipboardImageStart { transfer_id: 9, .. }
            ));
            assert_eq!(
                got_on_win_rx.recv().await.unwrap(),
                ClipboardChunk {
                    transfer_id: 9,
                    data: vec![9, 8, 7],
                }
            );
            assert_eq!(
                got_on_win_rx.recv().await.unwrap(),
                ClipboardFinish { transfer_id: 9 }
            );

            assert!(matches!(rx.next(None).await, FocusEnter { .. }));
            assert!(matches!(rx.next(None).await, FocusLeave { .. }));
        };

        tokio::select! {
            e = host(client, &tx, Duration::from_millis(40), host_clip_rx, |_| {}, move |m| {
                let _ = got_on_win_tx.send(m);
            }) => panic!("{e:?}"),
            e = receiver(server, &rx, LIVENESS, mac_clip_rx, move |m| {
                let _ = got_on_mac_tx.send(m);
            }) => panic!("{e:?}"),
            _ = exercise => (),
            _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("stalled"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "real-time TLS and pointer scheduling test"]
    async fn smooth_over_batched_tls() {
        measure_motion(80, Some(64)).await;
    }

    #[tokio::test]
    #[ignore = "real-time desktop pacing over TLS"]
    async fn desktop_motion_over_tls() {
        measure_motion(16, None).await;
    }

    #[tokio::test]
    async fn coalesced_swipe_over_tls_starts_at_the_visible_edge() {
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::with_move_bucket(Duration::ZERO, 12);
        let (_stop, stopped) = tokio::sync::oneshot::channel();
        let (events, mut output) = mpsc::unbounded_channel();
        let worker = crate::motion::Motion::new(None).run(&rx, stopped, |msg| {
            events.send(msg).unwrap();
        });
        let enter = FocusEnter {
            epoch: 1,
            x: 1439.,
            y: 450.,
        };
        tx.push(enter.clone()).unwrap();
        for i in 1..=12 {
            tx.push(PointerMove {
                epoch: 1,
                x: 1439. - 60. * i as f64,
                y: 450.,
                dx: -60.,
                dy: 0.,
            })
            .unwrap();
        }
        let check = async {
            assert_eq!(output.recv().await.unwrap(), enter);
            let mut last = 1439.;
            while last > 719. {
                let PointerMove { x, dx, .. } = output.recv().await.unwrap() else {
                    panic!("unexpected input");
                };
                if last == 1439. {
                    assert!((1423.0..1439.0).contains(&x));
                }
                assert!(x < last && x >= 719.);
                assert!((x - last - dx).abs() < 1e-6);
                last = x;
            }
        };
        tokio::select! {
            e = host(client, &tx, Duration::from_millis(16), unused_clip(), |_| {}, |_| {}) => panic!("{e:?}"),
            e = receiver(server, &rx, LIVENESS, unused_clip(), |_| {}) => panic!("{e:?}"),
            _ = worker => panic!("injection worker stopped"),
            _ = check => (),
            _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("swipe stalled"),
        }
    }

    async fn measure_motion(batch_ms: u64, smooth: Option<u64>) {
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::default();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (events, mut output) = tokio::sync::mpsc::unbounded_channel();
        let worker = crate::motion::Motion::new(smooth).run(&rx, stopped, |msg| {
            events.send((Instant::now(), msg)).unwrap();
        });
        let exercise = async {
            tx.push(FocusEnter {
                epoch: 1,
                x: 0.,
                y: 0.,
            })
            .unwrap();
            assert!(matches!(output.recv().await.unwrap().1, FocusEnter { .. }));
            let mut timer = tokio::time::interval(Duration::from_millis(4));
            for i in 1..=1500 {
                timer.tick().await;
                tx.push(PointerMove {
                    epoch: 1,
                    x: i as f64,
                    y: 0.,
                    dx: 1.,
                    dy: 0.,
                })
                .unwrap();
            }
            let mut times = Vec::new();
            let mut prev = 0.;
            let mut sum = 0.;
            while prev < 1500. {
                let (t, PointerMove { x, dx, .. }) = output.recv().await.unwrap() else {
                    panic!("unexpected event")
                };
                assert!(x > prev && x <= 1500.);
                sum += dx;
                prev = x;
                times.push(t);
            }
            assert!((sum - 1500f64).abs() < 0.0001);
            let elapsed = times.last().unwrap().duration_since(times[0]).as_secs_f64();
            let rate = (times.len() - 1) as f64 / elapsed;
            eprintln!(
                "batch={batch_ms}ms, {} output events in {elapsed:.2}s, {rate:.1} Hz",
                times.len()
            );
            assert!(rate > 40.);
            tx.push(FocusLeave { epoch: 2 }).unwrap();
            assert_eq!(output.recv().await.unwrap().1, FocusLeave { epoch: 2 });
            drop(stop);
        };
        // Keep the stop sender alive until the exercise completes.
        let run = async {
            tokio::join!(worker, exercise);
        };
        tokio::select! {
            e=host(client,&tx,Duration::from_millis(batch_ms),unused_clip(),|_|{},|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS,unused_clip(),|_|{})=>panic!("{e:?}"),
            _=run=>(),
            _=tokio::time::sleep(Duration::from_secs(12))=>panic!("stalled"),
        }
    }

    #[test]
    fn only_motion_onset_gets_a_short_burst() {
        let mut p = Pacer::default();
        let mut t = Instant::now();
        for ms in [16, 16, 50, 50, 50, 50] {
            let period = p.interval(t, Duration::from_millis(50), true);
            let next = p.sent(t, period);
            assert_eq!(next - t, Duration::from_millis(ms));
            t = next;
        }
        t += Duration::from_millis(200);
        assert_eq!(
            p.interval(t, Duration::from_millis(50), true),
            Duration::from_millis(16)
        );
        assert_eq!(
            p.interval(t, Duration::from_millis(8), true),
            Duration::from_millis(8)
        );
    }

    #[tokio::test]
    #[ignore = "real-time 50 ms TLS motion test"]
    async fn adaptive_motion_over_tls() {
        measure_motion(50, None).await;
    }

    #[test]
    fn idle_credit_is_bounded_and_sustained_rate_is_unchanged() {
        let period = Duration::from_millis(80);
        let mut p = Pacer::default();
        let start = Instant::now();
        let mut next = p.sent(start, period);
        assert_eq!(next - start, Duration::from_millis(16));
        for _ in 0..100 {
            let due = p.sent(next, period);
            assert_eq!(due - next, period);
            next = due;
        }
        let idle = next + Duration::from_secs(5);
        let first = p.sent(idle, period);
        assert_eq!(first - idle, Duration::from_millis(16));
        assert_eq!(p.sent(first, period) - first, period);
    }

    // Uses TLS loopback only. Never installs a hook or posts native events.
    #[tokio::test]
    async fn typing_and_wheel_keep_order_across_batches() {
        use mylink_core::KeyCode;
        let (client, server) = pair().await;
        let tx = InputQueue::default();
        let rx = InputQueue::default();
        let mut events = vec![FocusEnter {
            epoch: 1,
            x: 1.,
            y: 1.,
        }];
        let key = |code, pressed| Key {
            epoch: 1,
            code,
            pressed,
        };
        events.push(key(KeyCode::LEFT_SHIFT, true));
        for n in 4..=15 {
            events.push(key(KeyCode::keyboard(n), true));
            events.push(key(KeyCode::keyboard(n), false));
        }
        events.push(key(KeyCode::LEFT_SHIFT, false));
        events.push(Scroll {
            epoch: 1,
            dx: 0.,
            dy: 1.,
        });
        events.push(Scroll {
            epoch: 1,
            dx: 0.,
            dy: -1.,
        });
        events.push(FocusLeave { epoch: 2 });
        let send = async {
            for event in &events {
                tx.push(event.clone()).unwrap();
                tokio::time::sleep(Duration::from_millis(11)).await;
            }
        };
        let verify = async {
            for event in &events {
                assert_eq!(&rx.next(None).await, event);
            }
        };
        tokio::select! {
            e=host(client,&tx,Duration::from_millis(80),unused_clip(),|_|{},|_|{})=>panic!("{e:?}"),
            e=receiver(server,&rx,LIVENESS,unused_clip(),|_|{})=>panic!("{e:?}"),
            _=async {tokio::join!(send,verify);}=>(),
            _=tokio::time::sleep(Duration::from_secs(3))=>panic!("stalled"),
        }
    }
}
