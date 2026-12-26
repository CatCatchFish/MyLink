//! Continuous 120 Hz wall-clock polyline interpolation on the macOS injection thread.
//! No extrapolation past received targets, no network traffic, and zero idle timers.
use mylink_core::Point;
use mylink_protocol::WireMessage::{self, *};
use tokio::time::{Duration, Instant};

/// 120 Hz output cadence (exact 2x of 60 Hz displays and 1x of 120 Hz ProMotion).
const FRAME: Duration = Duration::from_micros(8333);
// One full refresh on a 60 Hz display, independent of interpolation speed.
const EDGE_FRAME: Duration = Duration::from_millis(17);
const ENTRY_STEP: f64 = 12.;
const LARGE_ENTRY: f64 = 64.;
const SCROLL_FRAME: Duration = Duration::from_millis(12);

fn snap_span(target_ms: f64) -> Duration {
    let frames = (target_ms / (FRAME.as_secs_f64() * 1000.0))
        .round()
        .max(1.0) as u32;
    FRAME * frames
}

#[derive(Clone, Copy, Debug)]
struct Waypoint {
    pos: Point,
    cum_delta: Point,
    cum_len: f64,
}

struct MovePlan {
    epoch: u64,
    start_pos: Point,
    waypoints: Vec<Waypoint>,
    total_len: f64,
    start_time: Instant,
    duration: Duration,
    next_tick: Instant,
    frame_idx: u32,
    emitted_delta: Point,
    start_fraction: f64,
}

impl MovePlan {
    fn total_delta(&self) -> Point {
        self.waypoints
            .last()
            .map_or(Point::default(), |w| w.cum_delta)
    }

    fn remaining_delta(&self) -> Point {
        let total = self.total_delta();
        Point::new(
            total.x - self.emitted_delta.x,
            total.y - self.emitted_delta.y,
        )
    }

    /// Samples the polyline at normalized progress `u` in `0.0..=1.0` by arc length.
    fn sample(&self, u: f64) -> (Point, Point) {
        let last = self.waypoints.last().unwrap();
        if u >= 1.0 || self.waypoints.len() == 1 {
            let t = u.clamp(0.0, 1.0);
            if t >= 1.0 {
                return (last.pos, last.cum_delta);
            }
            let pos = Point::new(
                self.start_pos.x + (last.pos.x - self.start_pos.x) * t,
                self.start_pos.y + (last.pos.y - self.start_pos.y) * t,
            );
            let cd = Point::new(last.cum_delta.x * t, last.cum_delta.y * t);
            return (pos, cd);
        }

        let u = u.clamp(0.0, 1.0);
        if self.total_len <= 1e-6 {
            let idx_f = u * self.waypoints.len() as f64;
            let i = (idx_f.floor() as usize).min(self.waypoints.len() - 1);
            let local_t = (idx_f - i as f64).clamp(0.0, 1.0);
            let prev_pos = if i == 0 {
                self.start_pos
            } else {
                self.waypoints[i - 1].pos
            };
            let prev_d = if i == 0 {
                Point::default()
            } else {
                self.waypoints[i - 1].cum_delta
            };
            let w = self.waypoints[i];
            return (
                Point::new(
                    prev_pos.x + (w.pos.x - prev_pos.x) * local_t,
                    prev_pos.y + (w.pos.y - prev_pos.y) * local_t,
                ),
                Point::new(
                    prev_d.x + (w.cum_delta.x - prev_d.x) * local_t,
                    prev_d.y + (w.cum_delta.y - prev_d.y) * local_t,
                ),
            );
        }

        let target_s = u * self.total_len;
        let mut prev_pos = self.start_pos;
        let mut prev_d = Point::default();
        let mut prev_s = 0.0;
        for w in &self.waypoints {
            if target_s <= w.cum_len {
                let seg_len = w.cum_len - prev_s;
                let local_t = if seg_len > 1e-9 {
                    ((target_s - prev_s) / seg_len).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                return (
                    Point::new(
                        prev_pos.x + (w.pos.x - prev_pos.x) * local_t,
                        prev_pos.y + (w.pos.y - prev_pos.y) * local_t,
                    ),
                    Point::new(
                        prev_d.x + (w.cum_delta.x - prev_d.x) * local_t,
                        prev_d.y + (w.cum_delta.y - prev_d.y) * local_t,
                    ),
                );
            }
            prev_pos = w.pos;
            prev_d = w.cum_delta;
            prev_s = w.cum_len;
        }
        (last.pos, last.cum_delta)
    }
}

struct ScrollPlan {
    epoch: u64,
    remaining: Point,
    next: Instant,
    steps: u32,
}

enum Pending {
    Move(MovePlan),
    Scroll(ScrollPlan),
    Leave { epoch: u64, at: Instant },
}

struct Entry {
    origin: Point,
    until: Instant,
    revealed: bool,
}

pub struct Motion {
    cursor: Point,
    last_packet: Option<Instant>,
    last_emit: Option<Instant>,
    avg_gap_ms: Option<f64>,
    entry: Option<Entry>,
    fixed_ms: Option<u64>,
    pending: Option<Pending>,
}

impl Motion {
    pub fn new(fixed_ms: Option<u64>) -> Self {
        Self {
            cursor: Point::default(),
            last_packet: None,
            last_emit: None,
            avg_gap_ms: None,
            entry: None,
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
        let mut extra = Vec::with_capacity(12);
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
                msg = queue.next(None) => {
                    extra.clear();
                    if let PointerMove { epoch, .. } = msg {
                        queue.drain_adjacent_moves(epoch, &mut extra);
                    }
                    self.input_batch(msg, &extra, Instant::now(), &mut inject);
                }
                _ = timer => self.tick(Instant::now(), &mut inject),
            }
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match &self.pending {
            Some(Pending::Move(m)) => Some(m.next_tick),
            Some(Pending::Scroll(s)) => Some(s.next),
            Some(Pending::Leave { at, .. }) => Some(*at),
            None => None,
        }
    }

    #[cfg(test)]
    fn input(&mut self, msg: WireMessage, now: Instant, emit: impl FnMut(WireMessage)) {
        self.input_batch(msg, &[], now, emit);
    }

    fn input_batch(
        &mut self,
        msg: WireMessage,
        extra_moves: &[WireMessage],
        now: Instant,
        mut emit: impl FnMut(WireMessage),
    ) {
        match msg {
            FocusEnter { x, y, .. } => {
                // A rapid re-entry must release the previous epoch first.
                if let Some(Pending::Leave { epoch, .. }) = self.pending.take() {
                    emit(FocusLeave { epoch });
                }
                self.cursor = Point::new(x, y);
                self.last_packet = Some(now);
                self.last_emit = Some(now);
                self.avg_gap_ms = None;
                // The first motion may already be coalesced into the same TLS write.
                self.entry = Some(Entry {
                    origin: self.cursor,
                    until: now + EDGE_FRAME,
                    revealed: false,
                });
                emit(msg);
            }
            FocusLeave { epoch } => {
                // Synthetic epoch 0 is a hard reset: never replay stale motion.
                if epoch != 0 {
                    self.flush_move(&mut emit, now);
                }
                // Hiding immediately after the final CGEventPost can make the
                // last visible position several samples short of the edge.
                let hide_at = self.last_emit.map(|t| t + EDGE_FRAME);
                self.entry = None;
                self.pending = None;
                self.last_packet = None;
                self.last_emit = None;
                self.avg_gap_ms = None;
                if let Some(at) = hide_at.filter(|at| epoch != 0 && *at > now) {
                    self.pending = Some(Pending::Leave { epoch, at });
                } else {
                    emit(msg);
                }
            }
            PointerMove {
                epoch,
                x,
                y,
                dx,
                dy,
            } => {
                self.flush_scroll(&mut emit);

                let carry = match self.pending.take() {
                    Some(Pending::Move(old)) if old.epoch == epoch => old.remaining_delta(),
                    _ => Point::default(),
                };

                let gap = self
                    .last_packet
                    .replace(now)
                    .map(|t| now.saturating_duration_since(t));
                let idle_start = gap.is_none_or(|g| g > Duration::from_millis(140));
                if let Some(g) = gap {
                    let g_ms = g.as_secs_f64() * 1000.0;
                    if (25.0..=140.0).contains(&g_ms) {
                        self.avg_gap_ms = Some(
                            self.avg_gap_ms
                                .map_or(g_ms, |prev| prev * 0.75 + g_ms * 0.25),
                        );
                    }
                }

                let mut waypoints = Vec::with_capacity(1 + extra_moves.len());
                let mut prev_pos = self.cursor;
                let mut cum_delta = Point::default();
                let mut cum_len = 0.0;

                let mut push_wp = |wx: f64, wy: f64, wdx: f64, wdy: f64| {
                    let pos = Point::new(wx, wy);
                    cum_len += (pos.x - prev_pos.x).hypot(pos.y - prev_pos.y);
                    cum_delta.x += wdx;
                    cum_delta.y += wdy;
                    waypoints.push(Waypoint {
                        pos,
                        cum_delta,
                        cum_len,
                    });
                    prev_pos = pos;
                };

                push_wp(x, y, dx + carry.x, dy + carry.y);
                for m in extra_moves {
                    if let PointerMove {
                        epoch: e,
                        x: wx,
                        y: wy,
                        dx: wdx,
                        dy: wdy,
                    } = *m
                    {
                        if e == epoch {
                            push_wp(wx, wy, wdx, wdy);
                        }
                    }
                }

                let n = waypoints.len();
                let final_pos = waypoints.last().unwrap().pos;
                let max_axis = (final_pos.x - self.cursor.x)
                    .abs()
                    .max((final_pos.y - self.cursor.y).abs());

                let mut span = if self.fixed_ms == Some(0) || (n == 1 && max_axis <= 2.0) {
                    Duration::ZERO
                } else if idle_start {
                    if n <= 1 {
                        Duration::ZERO
                    } else {
                        snap_span(((n as u64 - 1) * 16).min(80) as f64)
                    }
                } else if let Some(ms) = self.fixed_ms {
                    snap_span(ms as f64)
                } else {
                    let g_ms = gap.map_or(0.0, |g| g.as_secs_f64() * 1000.0);
                    if n == 1 && g_ms < 24.0 {
                        // Split sustained ~60 Hz input into two display steps.
                        // First half now, second in 8 ms, before the next packet.
                        if g_ms >= 13.0 && self.entry.as_ref().is_none_or(|e| now > e.until) {
                            FRAME * 2
                        } else {
                            Duration::ZERO
                        }
                    } else {
                        // Track the real arrival interval with a small +4 ms jitter cushion
                        // so 80 ms batches glide seamlessly without freezing between packets.
                        let target_ms = self.avg_gap_ms.unwrap_or(g_ms);
                        snap_span((target_ms + 4.0).clamp(16.0, 96.0))
                    }
                };

                // At the right/bottom edge only the cursor hotspot may be on
                // screen. Show a short step along the actual path before playing
                // a large first packet, even when movement smoothing is off.
                let mut start_fraction = 0.;
                let mut effective_start = now;
                if let Some(entry) = &mut self.entry {
                    let travelled =
                        (self.cursor.x - entry.origin.x).hypot(self.cursor.y - entry.origin.y);
                    if !entry.revealed && travelled < ENTRY_STEP && cum_len >= LARGE_ENTRY {
                        start_fraction = ENTRY_STEP / cum_len;
                        entry.revealed = true;
                        entry.until = now + EDGE_FRAME;
                    }
                    effective_start = entry.until.max(now);
                    // A retarget during the first frame must not bypass the
                    // approach, nor extend the hold on every incoming packet.
                    if entry.revealed {
                        if now >= entry.until + FRAME * 2 {
                            self.entry = None;
                        } else if cum_len >= LARGE_ENTRY - ENTRY_STEP {
                            span = span.max(FRAME * 4);
                        }
                    } else if travelled >= ENTRY_STEP {
                        self.entry = None;
                    }
                }
                if span.is_zero() && effective_start <= now {
                    let total = waypoints.last().unwrap().cum_delta;
                    self.cursor = final_pos;
                    self.last_emit = Some(now);
                    emit(PointerMove {
                        epoch,
                        x: final_pos.x,
                        y: final_pos.y,
                        dx: total.x,
                        dy: total.y,
                    });
                    return;
                }

                // Avoid emitting two cursor updates < 4 ms apart if a packet arrives
                // right after a scheduled 120 Hz frame; otherwise step immediately.
                let recent_emit = self
                    .last_emit
                    .filter(|&t| now >= t && now.saturating_duration_since(t) < FRAME / 2);

                let (start_time, next_tick, frame_idx, duration) = if effective_start > now {
                    let start = effective_start
                        .checked_sub(FRAME)
                        .unwrap_or(effective_start);
                    (start, effective_start, 1, span.max(FRAME))
                } else if span <= FRAME {
                    (now, now, 1, Duration::from_nanos(1))
                } else if let Some(last_t) = recent_emit {
                    let next = (last_t + FRAME).max(now + Duration::from_millis(1));
                    (now, next, 1, span)
                } else {
                    // Start 1 frame into the segment so frame 0 moves at the exact same
                    // uniform velocity as every subsequent 120 Hz frame (no sawtooth jump).
                    let start = now.checked_sub(FRAME).unwrap_or(now);
                    (start, now, 1, span)
                };

                let mut plan = MovePlan {
                    epoch,
                    start_pos: self.cursor,
                    waypoints,
                    total_len: cum_len,
                    start_time,
                    duration,
                    next_tick,
                    frame_idx,
                    emitted_delta: Point::default(),
                    start_fraction,
                };
                if start_fraction > 0. {
                    let (pos, delta) = plan.sample(start_fraction);
                    plan.emitted_delta = delta;
                    self.cursor = pos;
                    self.last_emit = Some(now);
                    emit(PointerMove {
                        epoch,
                        x: pos.x,
                        y: pos.y,
                        dx: delta.x,
                        dy: delta.y,
                    });
                }
                self.pending = Some(Pending::Move(plan));
                self.tick(now, emit);
            }
            Scroll {
                epoch,
                mut dx,
                mut dy,
            } => {
                // Keep scrolling at the correct cursor location and under the
                // correct modifiers. Combine only unfinished same-axis motion.
                self.flush_move(&mut emit, now);
                if let Some(Pending::Scroll(old)) = self.pending.as_ref() {
                    if old.epoch == epoch
                        && crate::queue::same_scroll_direction(
                            (old.remaining.x, old.remaining.y),
                            (dx, dy),
                        )
                    {
                        dx += old.remaining.x;
                        dy += old.remaining.y;
                    } else {
                        self.flush_scroll(&mut emit);
                    }
                }
                let amount = dx.abs().max(dy.abs());
                let steps = if self.fixed_ms == Some(0) || amount < 0.5 {
                    1
                } else if amount <= 1. {
                    4
                } else {
                    5
                };
                self.pending = Some(Pending::Scroll(ScrollPlan {
                    epoch,
                    remaining: Point::new(dx, dy),
                    next: now,
                    steps,
                }));
                self.tick(now, emit);
            }
            _ => {
                // Post the last drag position before mouse-up and land on the
                // intended pixel before a click or modifier change.
                self.flush_all(&mut emit, now);
                emit(msg);
            }
        }
    }

    fn tick(&mut self, now: Instant, mut emit: impl FnMut(WireMessage)) {
        match &mut self.pending {
            Some(Pending::Leave { epoch, at }) if now >= *at => {
                let epoch = *epoch;
                self.pending = None;
                emit(FocusLeave { epoch });
            }
            Some(Pending::Move(plan)) => {
                if now < plan.next_tick {
                    return;
                }
                let end = plan.start_time + plan.duration;
                let (u, done) = if now >= end || end.saturating_duration_since(now) < FRAME / 2 {
                    (1.0, true)
                } else {
                    let elapsed = now.saturating_duration_since(plan.start_time).as_secs_f64();
                    let u = (elapsed / plan.duration.as_secs_f64()).clamp(0.0, 1.0);
                    (u, u >= 0.999)
                };
                let progress = plan.start_fraction + (1. - plan.start_fraction) * u;
                let (pos, cum_d) = plan.sample(if done { 1.0 } else { progress });
                let dx = cum_d.x - plan.emitted_delta.x;
                let dy = cum_d.y - plan.emitted_delta.y;
                plan.emitted_delta = cum_d;
                self.cursor = pos;
                self.last_emit = Some(now);
                let epoch = plan.epoch;
                if done {
                    self.pending = None;
                } else {
                    // Advance frame index past `now` so late timer wakeups never burst.
                    while plan.start_time + FRAME * plan.frame_idx <= now {
                        plan.frame_idx += 1;
                    }
                    plan.next_tick = (plan.start_time + FRAME * plan.frame_idx).min(end);
                }
                emit(PointerMove {
                    epoch,
                    x: pos.x,
                    y: pos.y,
                    dx,
                    dy,
                });
            }
            Some(Pending::Scroll(s)) if now >= s.next => {
                let due = 1 + (now - s.next).as_nanos() / SCROLL_FRAME.as_nanos();
                let count = due.min(s.steps as u128) as u32;
                self.advance_scroll(count, &mut emit);
            }
            _ => {}
        }
    }

    fn flush_move(&mut self, emit: &mut impl FnMut(WireMessage), now: Instant) {
        if !matches!(self.pending, Some(Pending::Move(_))) {
            return;
        }
        if let Some(Pending::Move(plan)) = self.pending.take() {
            let last = *plan.waypoints.last().unwrap();
            let dx = last.cum_delta.x - plan.emitted_delta.x;
            let dy = last.cum_delta.y - plan.emitted_delta.y;
            self.cursor = last.pos;
            self.last_emit = Some(now);
            emit(PointerMove {
                epoch: plan.epoch,
                x: last.pos.x,
                y: last.pos.y,
                dx,
                dy,
            });
        }
    }

    fn flush_scroll(&mut self, emit: &mut impl FnMut(WireMessage)) {
        if let Some(Pending::Scroll(s)) = &self.pending {
            let steps = s.steps;
            self.advance_scroll(steps, emit);
        }
    }

    fn flush_all(&mut self, emit: &mut impl FnMut(WireMessage), now: Instant) {
        self.flush_move(emit, now);
        self.flush_scroll(emit);
    }

    fn advance_scroll(&mut self, count: u32, emit: &mut impl FnMut(WireMessage)) {
        let Some(Pending::Scroll(s)) = self.pending.as_mut() else {
            return;
        };
        // Linear deceleration: weights 4:3:2:1 for one notch. Late ticks
        // combine elapsed weights; a flush always sends the exact remainder.
        let fraction =
            (count * (2 * s.steps + 1 - count)) as f64 / (s.steps * (s.steps + 1)) as f64;
        let dx = s.remaining.x * fraction;
        let dy = s.remaining.y * fraction;
        s.steps -= count;
        s.remaining.x -= dx;
        s.remaining.y -= dy;
        s.next += SCROLL_FRAME * count;
        let epoch = s.epoch;
        if s.steps == 0 {
            self.pending = None;
        }
        emit(Scroll { epoch, dx, dy });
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
    fn eighty_ms_stream_runs_at_120hz_with_uniform_velocity_and_zero_drift() {
        let mut m = Motion::new(None);
        let start = Instant::now();
        m.input(enter(), start, |_| {});
        let mut frames = Vec::new();
        for i in 1..=20 {
            let now = start + Duration::from_millis(i * 80);
            m.input(movement(i as f64 * 80., 80.), now, |e| {
                frames.push((now, e))
            });
            while let Some(next) = m.deadline() {
                if next >= start + Duration::from_millis((i + 1) * 80) {
                    break;
                }
                m.tick(next, |e| frames.push((next, e)));
            }
        }
        // Finish the tail of the last packet.
        while let Some(next) = m.deadline() {
            m.tick(next, |e| frames.push((next, e)));
        }

        // Expect ~10 frames per 80 ms packet (~120 Hz), monotonic, exact total delta.
        assert!(
            frames.len() >= 180,
            "expected ~120 Hz output, got {}",
            frames.len()
        );
        let mut prev = 0.;
        let mut total_dx = 0.;
        let mut step_sizes = Vec::new();
        for (_, event) in frames {
            let PointerMove { x, dx, .. } = event else {
                panic!()
            };
            assert!(x > prev && x <= 1600.0001);
            assert!((x - prev - dx).abs() < 1e-6);
            total_dx += dx;
            step_sizes.push(dx);
            prev = x;
        }
        assert!((prev - 1600.).abs() < 1e-6);
        assert!((total_dx - 1600.).abs() < 1e-6);
        // Check steady-state frames have smooth uniform velocity (no 2x sawtooth jumps).
        let steady = &step_sizes[20..step_sizes.len() - 5];
        let min_step = steady.iter().copied().fold(f64::INFINITY, f64::min);
        let max_step = steady.iter().copied().fold(0.0, f64::max);
        assert!(
            max_step / min_step < 1.35,
            "sawtooth stutter detected: min={min_step:.2}, max={max_step:.2}"
        );
    }

    #[test]
    fn curved_sub_batch_waypoints_preserve_trajectory_and_total_delta() {
        let mut m = Motion::new(Some(80));
        let start = Instant::now();
        m.input(enter(), start, |_| {});
        // Move along a right-angle L-shaped path packed into one 80 ms batch:
        // (0,0) -> (40,0) -> (40,40).
        let wp1 = PointerMove {
            epoch: 1,
            x: 40.,
            y: 0.,
            dx: 40.,
            dy: 0.,
        };
        let wp2 = PointerMove {
            epoch: 1,
            x: 40.,
            y: 40.,
            dx: 0.,
            dy: 40.,
        };
        let mut frames = Vec::new();
        let t0 = start + Duration::from_millis(80);
        m.input_batch(wp1, &[wp2], t0, |e| frames.push(e));
        while let Some(next) = m.deadline() {
            m.tick(next, |e| frames.push(e));
        }

        // Must pass near the corner (40, 0) rather than cutting diagonally through (20, 20)!
        let saw_corner = frames
            .iter()
            .any(|e| matches!(e, PointerMove { x, y, .. } if *x >= 35. && *y <= 5.));
        assert!(
            saw_corner,
            "trajectory cut corner instead of following waypoints: {frames:?}"
        );
        let (sum_dx, sum_dy) = frames.iter().fold((0., 0.), |(ax, ay), e| match e {
            PointerMove { dx, dy, .. } => (ax + dx, ay + dy),
            _ => (ax, ay),
        });
        assert!((sum_dx - 40.).abs() < 1e-6);
        assert!((sum_dy - 40.).abs() < 1e-6);
        assert!(
            matches!(frames.last(), Some(PointerMove { x, y, .. }) if (*x - 40.).abs() < 1e-6 && (*y - 40.).abs() < 1e-6)
        );
    }

    #[test]
    fn retarget_then_flush_before_release_preserves_relative_motion() {
        let now = Instant::now();
        let mut m = Motion::new(Some(64));
        m.input(enter(), now, |_| {});
        let mut frames = Vec::new();
        let t1 = now + Duration::from_millis(50);
        m.input(movement(100., 100.), t1, |e| frames.push(e));
        let t2 = t1 + FRAME;
        m.input(movement(60., -40.), t2, |e| frames.push(e));
        let up = Button {
            epoch: 1,
            button: mylink_core::MouseButton::Left,
            pressed: false,
        };
        m.input(up.clone(), t2, |e| frames.push(e));
        assert_eq!(frames.last(), Some(&up));
        assert!(
            matches!(frames[frames.len() - 2], PointerMove { x, .. } if (x - 60.).abs() < 1e-6)
        );
        let total: f64 = frames
            .iter()
            .map(|m| match m {
                PointerMove { dx, .. } => *dx,
                _ => 0.,
            })
            .sum();
        assert!((total - 60.).abs() < 1e-6);
        assert!(m.deadline().is_none());
    }

    #[test]
    fn no_stale_motion_after_reset_or_timer_delay() {
        let now = Instant::now();
        let mut m = Motion::new(Some(64));
        m.input(enter(), now, |_| {});
        let t1 = now + Duration::from_millis(50);
        m.input(movement(100., 100.), t1, |_| {});
        let mut frames = Vec::new();
        m.tick(t1 + Duration::from_secs(1), |e| frames.push(e));
        assert_eq!(frames.len(), 1);
        assert!(matches!(frames[0], PointerMove { x, .. } if (x - 100.).abs() < 1e-6));
        m.input(movement(0., -100.), t1 + Duration::from_secs(2), |_| {});
        m.input(FocusLeave { epoch: 0 }, t1 + Duration::from_secs(2), |_| {});
        m.tick(t1 + Duration::from_secs(3), |_| panic!("stale move"));
        assert!(m.deadline().is_none());
    }

    #[test]
    fn direct_mode_and_idle_start_do_not_wait() {
        let now = Instant::now();
        for ms in [None, Some(0), Some(64)] {
            let mut m = Motion::new(ms);
            m.input(enter(), now, |_| {});
            // After idle (> 140 ms), the very first move lands immediately with 0 ms delay.
            let t_idle = now + Duration::from_millis(200);
            let mut out = Vec::new();
            m.input(movement(40., 40.), t_idle, |e| out.push(e));
            assert_eq!(out, vec![movement(40., 40.)]);
            assert!(m.deadline().is_none());
        }
        // Direct streams pass through immediately once the edge is visible.
        let mut m = Motion::new(None);
        m.input(enter(), now, |_| {});
        let mut out = Vec::new();
        m.input(movement(40., 40.), now + EDGE_FRAME, |e| out.push(e));
        assert_eq!(out, vec![movement(40., 40.)]);
        assert!(m.deadline().is_none());
    }

    #[test]
    fn wheel_eases_and_catches_up_without_losing_distance() {
        let t = Instant::now();
        let mut m = Motion::new(None);
        let mut deltas = vec![];
        let mut collect = |e| {
            if let Scroll { dx, .. } = e {
                deltas.push(dx);
            }
        };
        let wheel = |dx| Scroll {
            epoch: 1,
            dx,
            dy: 0.,
        };
        m.input(wheel(1.), t, &mut collect);
        for i in 1..4 {
            m.tick(t + SCROLL_FRAME * i, &mut collect);
        }
        assert!(deltas.windows(2).all(|p| p[0] > p[1]));
        assert!((deltas.iter().sum::<f64>() - 1.).abs() < 1e-10);
        let mut total = 0.;
        let mut add = |e| {
            if let Scroll { dx, .. } = e {
                total += dx;
            }
        };
        m.input(wheel(2.), t, &mut add);
        m.input(wheel(1.), t + SCROLL_FRAME, &mut add);
        m.tick(t + SCROLL_FRAME * 10, &mut add);
        assert!((total - 3.).abs() < 1e-10);
        assert!(m.deadline().is_none());
        m.input(wheel(0.1), t, |e| assert_eq!(e, wheel(0.1)));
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
        assert_eq!(out, vec![wheel(0.4)]);
        m.tick(t + SCROLL_FRAME, |e| out.push(e));
        m.input(wheel(-2.), t + SCROLL_FRAME, |e| out.push(e));
        let key = Key {
            epoch: 1,
            code: mylink_core::KeyCode::LEFT_CTRL,
            pressed: true,
        };
        m.input(key.clone(), t + SCROLL_FRAME, |e| out.push(e));
        assert_eq!(out.len(), 6);
        assert_eq!(out.last(), Some(&key));
        for (msg, expected) in out[..5].iter().zip([0.4, 0.3, 0.3, -2. / 3., -4. / 3.]) {
            let Scroll { dy, .. } = msg else {
                panic!("wheel order")
            };
            assert!((*dy - expected).abs() < 1e-10);
        }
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
        assert_eq!(events[0], start);
        assert_eq!(motion.cursor.x, 1427.);
        motion.tick(t + FRAME, |e| events.push(e));
        assert_eq!(events.len(), 2);
        motion.tick(t + EDGE_FRAME, |e| events.push(e));
        assert!(motion.cursor.x < 1427.);
        motion.input(movement(1439., 639.), t + Duration::from_millis(50), |e| {
            events.push(e)
        });
        motion.input(
            FocusLeave { epoch: 2 },
            t + Duration::from_millis(50),
            |e| events.push(e),
        );
        assert!(matches!(
            events[events.len() - 1],
            PointerMove { x, .. } if (x - 1439.).abs() < 1e-6
        ));
        let hide = t + Duration::from_millis(50) + EDGE_FRAME;
        assert_eq!(motion.deadline(), Some(hide));
        motion.tick(hide, |e| events.push(e));
        assert_eq!(events.last(), Some(&FocusLeave { epoch: 2 }));
        assert_eq!(motion.deadline(), None);
    }

    #[test]
    fn sixteen_ms_stream_lands_before_next_packet_without_drift() {
        let t = Instant::now();
        let mut m = Motion::new(None);
        m.input(enter(), t, |_| {});
        let mut total = 0.;
        for i in 1..=100 {
            let now = t + Duration::from_millis(16 * i + 4);
            let mut emit = |msg| {
                if let PointerMove { dx, .. } = msg {
                    total += dx;
                }
            };
            m.input(movement(20. * i as f64, 20.), now, &mut emit);
            assert_eq!(m.cursor.x, 20. * i as f64 - 10.);
            m.tick(now + FRAME, emit);
            assert_eq!(m.cursor.x, 20. * i as f64);
            assert_eq!(m.deadline(), None);
        }
        assert_eq!(total, 2000.);
    }

    #[test]
    fn fast_entry_shows_a_near_edge_step_before_crossing_half_a_display() {
        for smooth in [None, Some(0), Some(64)] {
            for (x, y, dx, dy) in [
                (1439., 450., -720., 80.),
                (0., 450., 720., -80.),
                (400., -900., 0., 450.),
                (400., -1., 0., -450.),
            ] {
                for gap in [0, 16, 19, 80, 200] {
                    let t = Instant::now();
                    let mut m = Motion::new(smooth);
                    m.input(FocusEnter { epoch: 1, x, y }, t, |_| {});
                    let mut moves = Vec::new();
                    let first = t + Duration::from_millis(gap);
                    m.input(
                        PointerMove {
                            epoch: 1,
                            x: x + dx,
                            y: y + dy,
                            dx,
                            dy,
                        },
                        first,
                        |e| moves.push(e),
                    );
                    m.tick(first + Duration::from_millis(16), |e| moves.push(e));
                    let distance = (m.cursor.x - x).hypot(m.cursor.y - y);
                    assert!(
                        (8.0..=16.0).contains(&distance),
                        "gap={gap} first visible step={distance}"
                    );
                    while let Some(next) = m.deadline() {
                        m.tick(next, |e| moves.push(e));
                    }
                    assert!(moves.len() >= 4);
                    assert_eq!(m.cursor, Point::new(x + dx, y + dy));
                    let mut sum = Point::default();
                    for msg in moves {
                        if let PointerMove { dx, dy, .. } = msg {
                            sum.x += dx;
                            sum.y += dy;
                        }
                    }
                    assert!((sum.x - dx).abs() < 1e-6 && (sum.y - dy).abs() < 1e-6);
                }
            }
        }
    }

    #[test]
    fn new_packets_do_not_restart_entry_or_lose_a_click() {
        let t = Instant::now();
        let mut m = Motion::new(None);
        let mut out = Vec::new();
        m.input(enter(), t, |_| {});
        for (ms, x, dx) in [(0, 500., 500.), (5, 610., 110.), (16, 750., 140.)] {
            m.input(movement(x, dx), t + Duration::from_millis(ms), |e| {
                out.push(e)
            });
            assert_eq!(m.cursor.x, ENTRY_STEP);
            assert_eq!(m.deadline(), Some(t + EDGE_FRAME));
        }
        m.tick(t + EDGE_FRAME, |e| out.push(e));
        assert!(m.cursor.x > ENTRY_STEP && m.cursor.x < 300.);
        let click = Button {
            epoch: 1,
            button: mylink_core::MouseButton::Left,
            pressed: true,
        };
        m.input(click.clone(), t + EDGE_FRAME, |e| out.push(e));
        assert_eq!(out.last(), Some(&click));
        assert_eq!(m.cursor.x, 750.);
        let dx: f64 = out
            .iter()
            .map(|e| match e {
                PointerMove { dx, .. } => *dx,
                _ => 0.,
            })
            .sum();
        assert!((dx - 750.).abs() < 1e-6);
        assert!(m.deadline().is_none());
    }

    #[test]
    fn rapid_reentry_cannot_hide_the_new_cursor() {
        let t = Instant::now();
        let mut m = Motion::new(None);
        m.input(enter(), t, |_| {});
        m.input(FocusLeave { epoch: 2 }, t, |_| panic!("early hide"));
        let mut out = Vec::new();
        let next = FocusEnter {
            epoch: 3,
            x: 0.,
            y: 12.,
        };
        m.input(next.clone(), t + FRAME, |e| out.push(e));
        assert_eq!(out, vec![FocusLeave { epoch: 2 }, next]);
        m.tick(t + EDGE_FRAME, |_| panic!("stale hide"));
    }
}
