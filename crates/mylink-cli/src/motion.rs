//! Interpolate received positions only on the injection thread. No prediction,
//! network traffic or idle timer. A late timer skips obsolete intermediate steps.
use mylink_core::Point;
use mylink_protocol::WireMessage::{self, *};
use tokio::time::{Duration, Instant};

const FRAME: Duration = Duration::from_millis(16);

struct Segment {
    epoch: u64,
    target: Point,
    remaining: Point,
    next: Instant,
    steps: u32,
}

pub struct Motion {
    cursor: Point,
    last_packet: Option<Instant>,
    fixed_ms: Option<u64>,
    pending: Option<Segment>,
}

impl Motion {
    pub fn new(fixed_ms: Option<u64>) -> Self {
        Self {
            cursor: Point::default(),
            last_packet: None,
            fixed_ms,
            pending: None,
        }
    }

    pub async fn run(
        mut self,
        queue: &crate::InputQueue,
        mut stopped: tokio::sync::oneshot::Receiver<()>,
        mut inject: impl FnMut(WireMessage),
    ) {
        loop {
            let timer = async {
                match self.deadline() {
                    Some(t) => tokio::time::sleep_until(t).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                _ = &mut stopped => break,
                msg = queue.next(None) => self.input(msg, Instant::now(), &mut inject),
                _ = timer => self.tick(Instant::now(), &mut inject),
            }
        }
    }

    fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|s| s.next)
    }

    // The first step is immediate. With 80 ms packets, the remaining steps
    // land at +16, +32, +48 and +64 ms. Do not stretch an idle gap.
    fn steps(&mut self, now: Instant) -> u32 {
        let gap = self
            .last_packet
            .replace(now)
            .map(|t| now.saturating_duration_since(t).as_millis() as u64);
        match self.fixed_ms {
            Some(ms) => 1 + (ms / 16) as u32,
            None => match gap {
                Some(ms @ 40..=125) => ((ms + 8) / 16).min(6) as u32,
                _ => 1,
            },
        }
    }

    fn input(&mut self, msg: WireMessage, now: Instant, mut emit: impl FnMut(WireMessage)) {
        match msg {
            FocusEnter { x, y, .. } => {
                self.pending = None;
                self.cursor = Point::new(x, y);
                self.last_packet = Some(now);
                emit(msg);
            }
            FocusLeave { .. } => {
                self.pending = None;
                self.last_packet = None;
                emit(msg);
            }
            PointerMove {
                epoch,
                x,
                y,
                mut dx,
                mut dy,
            } => {
                if let Some(old) = self.pending.take().filter(|s| s.epoch == epoch) {
                    dx += old.remaining.x;
                    dy += old.remaining.y;
                }
                let steps = self.steps(now);
                self.pending = Some(Segment {
                    epoch,
                    target: Point::new(x, y),
                    remaining: Point::new(dx, dy),
                    next: now,
                    steps,
                });
                self.tick(now, emit);
            }
            _ => {
                // Post the last drag position before mouse-up and land on the
                // intended pixel before a click, modifier change or scroll.
                if let Some(s) = self.pending.as_ref() {
                    self.advance(s.steps, &mut emit);
                }
                emit(msg);
            }
        }
    }

    fn tick(&mut self, now: Instant, mut emit: impl FnMut(WireMessage)) {
        if let Some(s) = &self.pending {
            if now >= s.next {
                let due = 1 + (now - s.next).as_nanos() / FRAME.as_nanos();
                self.advance(due.min(s.steps as u128) as u32, &mut emit);
            }
        }
    }

    fn advance(&mut self, count: u32, emit: &mut impl FnMut(WireMessage)) {
        let s = self.pending.as_mut().unwrap();
        let fraction = count as f64 / s.steps as f64;
        let dx = s.remaining.x * fraction;
        let dy = s.remaining.y * fraction;
        s.steps -= count;
        if s.steps == 0 {
            self.cursor = s.target;
        } else {
            self.cursor.x += (s.target.x - self.cursor.x) * fraction;
            self.cursor.y += (s.target.y - self.cursor.y) * fraction;
            s.remaining.x -= dx;
            s.remaining.y -= dy;
            s.next += FRAME * count;
        }
        emit(PointerMove {
            epoch: s.epoch,
            x: self.cursor.x,
            y: self.cursor.y,
            dx,
            dy,
        });
        if s.steps == 0 {
            self.pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn movement(x: f64, dx: f64) -> WireMessage {
        PointerMove {
            epoch: 1,
            x,
            y: 0.,
            dx,
            dy: 0.,
        }
    }
    fn enter() -> WireMessage {
        FocusEnter {
            epoch: 1,
            x: 0.,
            y: 0.,
        }
    }

    #[test]
    fn eighty_ms_stream_yields_five_even_steps_per_packet() {
        let mut m = Motion::new(None);
        let start = Instant::now();
        m.input(enter(), start, |_| {});
        let mut frames = Vec::new();
        for i in 1..=100 {
            let now = start + Duration::from_millis(i * 80);
            m.input(movement(i as f64 * 50., 50.), now, |e| frames.push(e));
            for n in 1..5 {
                m.tick(now + FRAME * n, |e| frames.push(e));
            }
            assert!(m.deadline().is_none());
        }
        assert_eq!(frames.len(), 500);
        for (i, event) in frames.into_iter().enumerate() {
            assert_eq!(event, movement((i + 1) as f64 * 10., 10.));
        }
    }

    #[test]
    fn retarget_then_flush_before_release_preserves_relative_motion() {
        let now = Instant::now();
        let mut m = Motion::new(Some(64));
        let mut frames = Vec::new();
        m.input(movement(100., 100.), now, |e| frames.push(e));
        m.input(movement(60., -40.), now + FRAME, |e| frames.push(e));
        let up = Button {
            epoch: 1,
            button: mylink_core::MouseButton::Left,
            pressed: false,
        };
        m.input(up.clone(), now + FRAME, |e| frames.push(e));
        assert_eq!(
            frames,
            vec![
                movement(20., 20.),
                movement(28., 8.),
                movement(60., 32.),
                up
            ]
        );
        assert!(m.deadline().is_none());
    }

    #[test]
    fn no_stale_motion_after_reset_or_timer_delay() {
        let now = Instant::now();
        let mut m = Motion::new(Some(64));
        m.input(movement(100., 100.), now, |_| {});
        let mut frames = Vec::new();
        m.tick(now + Duration::from_secs(1), |e| frames.push(e));
        assert_eq!(frames, vec![movement(100., 80.)]);
        m.input(movement(0., -100.), now + Duration::from_secs(2), |_| {});
        m.input(
            FocusLeave { epoch: 0 },
            now + Duration::from_secs(2),
            |_| {},
        );
        m.tick(now + Duration::from_secs(3), |_| panic!("stale move"));
        assert!(m.deadline().is_none());
    }

    #[test]
    fn direct_mode_and_fast_streams_do_not_wait() {
        let now = Instant::now();
        for ms in [None, Some(0)] {
            let mut m = Motion::new(ms);
            m.input(enter(), now, |_| {});
            m.input(movement(40., 40.), now + FRAME, |e| {
                assert_eq!(e, movement(40., 40.))
            });
            assert!(m.deadline().is_none());
        }
    }
}
