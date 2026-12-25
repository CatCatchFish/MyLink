//! Opt-in test of a real, authenticated receiver without generating input.
//! This replaces the current host session. Stop the host before running.
use anyhow::{ensure, Context, Result};
use mylink_protocol::WireMessage::{Ping, Pong};
use tokio::time::{interval, timeout, Duration, Instant, MissedTickBehavior};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let addr = std::env::args()
        .nth(1)
        .context("expected receiver IP:port")?
        .parse()?;
    let pin = std::env::var("MYLINK_PIN")?;
    let mut intervals = std::env::args()
        .skip(2)
        .map(|arg| arg.parse::<u64>())
        .collect::<Result<Vec<_>, _>>()?;
    if intervals.is_empty() {
        intervals.extend([8, 16, 40, 80]);
    }
    for ms in intervals {
        ensure!((8..=100).contains(&ms), "expected intervals in 8..=100 ms");
        let ch = mylink_net::connect_to_receiver(addr, &pin).await?;
        let (mut reader, mut writer) = ch.split();

        let count = 8000 / ms;
        let mut sent = Vec::new();
        let mut received = Vec::new();
        let send = async {
            let mut tick = interval(Duration::from_millis(ms));
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            for seq in 1..=count {
                tick.tick().await;
                sent.push(Instant::now());
                timeout(Duration::from_secs(2), writer.send_msg(&Ping { seq }))
                    .await
                    .context("write stalled")??;
            }
            Ok::<(), anyhow::Error>(())
        };
        let recv = async {
            for n in 1..=count {
                let pong = timeout(Duration::from_secs(2), reader.recv_msg())
                    .await
                    .context("no reply for 2s")??;
                ensure!(pong == Pong { seq: n }, "unexpected reply");
                received.push(Instant::now());
            }
            Ok::<(), anyhow::Error>(())
        };
        let result = tokio::try_join!(send, recv);
        let mut latencies: Vec<_> = received
            .iter()
            .zip(&sent)
            .map(|(r, s)| r.duration_since(*s).as_millis())
            .collect();
        latencies.sort_unstable();
        println!(
            "interval={ms}ms sent={} received={} p95_ms={:?} max_ms={:?}",
            sent.len(),
            received.len(),
            latencies.get(latencies.len() * 95 / 100),
            latencies.last()
        );
        #[cfg(windows)]
        println!("{}", writer.tcp_stats());
        if let Err(e) = result {
            println!("{e:#}");
        } else {
            writer.shutdown().await;
        }
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    Ok(())
}
