//! Interpolate received positions only on the injection thread. No prediction,
//! network traffic or idle timer. A late timer skips obsolete intermediate steps.
use mylink_core::Point;
use mylink_protocol::WireMessage::{self, *};
use tokio::time::{Duration, Instant};

const FRAME: Duration = Duration::from_millis(16);

enum Action {
    Move(Point),
    Scroll,
}

struct Segment {
    epoch: u64,
    action: Action,
    first_fraction: f64,
    remaining: Point,
    next: Instant,
    steps: u32,
}

pub struct Motion {
    cursor: Point,
    direction: Point,
    last_packet: Option<Instant>,
    entry_until: Option<Instant>,
    fixed_ms: Option<u64>,
    pending: Option<Segment>,
}

impl Motion {
    pub fn new(fixed_ms: Option<u64>) -> Self {
        Self {
            cursor: Point::default(),
            direction: Point::default(),
            last_packet: None,
            entry_until: None,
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
                self.direction = Point::default();
                self.last_packet = Some(now);
                // Enter and the first coalesced move often arrive in one TLS
                // write. Give the actual edge one display frame before moving.
                self.entry_until = Some(now + FRAME);
                emit(msg);
            }
            FocusLeave { epoch } => {
                // Synthetic epoch 0 is a hard reset: never replay stale motion.
                if epoch != 0 {
                    if let Some(s) = self
                        .pending
                        .as_ref()
                        .filter(|s| matches!(s.action, Action::Move(_)))
                    {
                        self.advance(s.steps, &mut emit);
                    }
                }
                self.entry_until = None;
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
                if let Some(old) = self.pending.as_ref() {
                    if matches!(old.action, Action::Scroll) {
                        self.advance(old.steps, &mut emit);
                    }
                }
                let delta = Point::new(dx, dy);
                let restart = self.last_packet.is_none_or(|last| {
                    now.saturating_duration_since(last) > Duration::from_millis(140)
                }) || dx * self.direction.x + dy * self.direction.y <= 0.;
                self.direction = delta;
                if let Some(old) = self.pending.take().filter(|s| s.epoch == epoch) {
                    dx += old.remaining.x;
                    dy += old.remaining.y;
                }
                let mut steps = self.steps(now);
                // A tiny correction should settle immediately. Larger moves
                // respond on arrival, without predicting past the real target.
                if (x - self.cursor.x).abs().max((y - self.cursor.y).abs()) <= 3. {
                    steps = 1;
                }
                self.pending = Some(Segment {
                    epoch,
                    action: Action::Move(Point::new(x, y)),
                    first_fraction: if restart { 0.55 } else { 0.32 },
                    remaining: Point::new(dx, dy),
                    next: self.entry_until.unwrap_or(now).max(now),
                    steps,
                });
                self.tick(now, emit);
            }
            Scroll {
                epoch,
                mut dx,
                mut dy,
            } => {
                // Keep scrolling at the correct cursor location and under the
                // correct modifiers. Combine only unfinished same-axis motion.
                if let Some(old) = self.pending.as_ref() {
                    if matches!(old.action, Action::Scroll)
                        && old.epoch == epoch
                        && crate::queue::same_scroll_direction(
                            (old.remaining.x, old.remaining.y),
                            (dx, dy),
                        )
                    {
                        dx += old.remaining.x;
                        dy += old.remaining.y;
                    } else {
                        self.advance(old.steps, &mut emit);
                    }
                }
                let amount = dx.abs().max(dy.abs());
                let steps = if self.fixed_ms == Some(0) || amount < 0.5 {
                    1
                } else if amount <= 1. {
                    3
                } else {
                    4
                };
                self.pending = Some(Segment {
                    epoch,
                    action: Action::Scroll,
                    first_fraction: 0.5,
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
        let fraction = (count as f64 / s.steps as f64).max(s.first_fraction);
        s.first_fraction = 0.;
        let dx = s.remaining.x * fraction;
        let dy = s.remaining.y * fraction;
        s.steps -= count;
        s.remaining.x -= dx;
        s.remaining.y -= dy;
        s.next += FRAME * count;
        match s.action {
            Action::Move(target) => {
                if s.steps == 0 {
                    self.cursor = target;
                } else {
                    self.cursor.x += (target.x - self.cursor.x) * fraction;
                    self.cursor.y += (target.y - self.cursor.y) * fraction;
                }
                emit(PointerMove {
                    epoch: s.epoch,
                    x: self.cursor.x,
                    y: self.cursor.y,
                    dx,
                    dy,
                });
            }
            Action::Scroll => emit(Scroll {
                epoch: s.epoch,
                dx,
                dy,
            }),
        }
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
    fn eighty_ms_stream_keeps_five_steps_and_reaches_each_target() {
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
        let mut prev = 0.;
        for (i, event) in frames.into_iter().enumerate() {
            let PointerMove { x, dx, .. } = event else {
                panic!()
            };
            assert!(x > prev && x <= ((i / 5) + 1) as f64 * 50.);
            assert!((x - prev - dx).abs() < 1e-8);
            if i % 5 == 4 {
                assert_eq!(x, ((i / 5) + 1) as f64 * 50.);
            }
            prev = x;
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
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[3], up);
        assert!(matches!(frames[2], PointerMove { x: 60., .. }));
        let total: f64 = frames
            .iter()
            .map(|m| match m {
                PointerMove { dx, .. } => *dx,
                _ => 0.,
            })
            .sum();
        assert!((total - 60.).abs() < 1e-8);
        assert!(m.deadline().is_none());
    }

    #[test]
    fn no_stale_motion_after_reset_or_timer_delay() {
        let now = Instant::now();
        let mut m = Motion::new(Some(64));
        m.input(movement(100., 100.), now, |_| {});
        let mut frames = Vec::new();
        m.tick(now + Duration::from_secs(1), |e| frames.push(e));
        assert!(matches!(frames.as_slice(),[PointerMove{x:100.,dx,..}] if (*dx-45.).abs()<1e-8));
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

    #[test]
    fn immediate_response_to_start_reversal_and_fine_adjustment() {
        let mut m = Motion::new(Some(64));
        let t = Instant::now();
        let mut x = 0.;
        let mut record = |e| {
            if let PointerMove { x: pos, .. } = e {
                x = pos;
            }
        };
        m.input(movement(100., 100.), t, &mut record);
        assert!(m.cursor.x >= 50.);
        m.tick(t + FRAME * 4, &mut record);
        m.input(movement(0., -100.), t + FRAME * 5, &mut record);
        assert!(m.cursor.x <= 50.);
        m.tick(t + FRAME * 9, &mut record);
        m.input(movement(2., 2.), t + FRAME * 10, &mut record);
        assert_eq!(x, 2.);
        assert!(m.deadline().is_none());
    }

    #[test]
    fn wheel_keeps_total_and_flushes_before_modifiers() {
        let mut m = Motion::new(Some(64));
        let t = Instant::now();
        let wheel = |dy| Scroll {
            epoch: 1,
            dx: 0.,
            dy,
        };
        let mut out = Vec::new();
        m.input(wheel(1.), t, |e| out.push(e));
        assert_eq!(out, vec![wheel(0.5)]);
        m.tick(t + FRAME, |e| out.push(e));
        m.input(wheel(-2.), t + FRAME, |e| out.push(e));
        let key = Key {
            epoch: 1,
            code: mylink_core::KeyCode::LEFT_CTRL,
            pressed: true,
        };
        m.input(key.clone(), t + FRAME, |e| out.push(e));
        assert_eq!(
            out,
            vec![
                wheel(0.5),
                wheel(0.25),
                wheel(0.25),
                wheel(-1.),
                wheel(-1.),
                key
            ]
        );
        assert!(m.deadline().is_none());
    }

    #[test]
    fn batched_entry_is_visible_before_motion_and_normal_leave_finishes_at_edge() {
        let mut motion = Motion::new(Some(64));
        let t = Instant::now();
        let mut events = Vec::new();
        let start = FocusEnter {
            epoch: 1,
            x: 1439.,
            y: 0.,
        };
        motion.input(start.clone(), t, |e| events.push(e));
        motion.input(movement(800., -639.), t, |e| events.push(e));
        assert_eq!(events, vec![start]);
        motion.tick(t + FRAME, |e| events.push(e));
        assert!(motion.cursor.x < 1439.);
        motion.input(movement(1439., 639.), t + FRAME * 2, |e| events.push(e));
        motion.input(FocusLeave { epoch: 2 }, t + FRAME * 2, |e| events.push(e));
        assert!(matches!(
            events[events.len() - 2],
            PointerMove { x: 1439., .. }
        ));
        assert_eq!(motion.deadline(), None);
    }
}
