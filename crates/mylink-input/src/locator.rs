//! Event-driven shake detection. Only the active desktop draws a short, click-through trail.
use mylink_core::Point;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
pub(crate) mod win;

static ENABLED: AtomicBool = AtomicBool::new(true);
static GENERATION: AtomicUsize = AtomicUsize::new(0);

pub fn set_enabled(enabled: bool) {
    if ENABLED.swap(enabled, Ordering::Relaxed) && !enabled {
        cancel();
    }
}

pub(crate) fn cancel() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

#[derive(Default)]
pub(crate) struct Shake {
    x: Axis,
    y: Axis,
    last_motion: Option<Instant>,
    cooldown: Option<Instant>,
}

#[derive(Default)]
struct Axis {
    direction: f64,
    distance: f64,
    backwards: f64,
    // Start times of the current stroke and its five immediate predecessors.
    starts: [Option<Instant>; 6],
    reversal: Option<Instant>,
}

const MIN_STROKE: f64 = 120.;
const SHAKE_WINDOW: Duration = Duration::from_millis(650);
const MAX_PAUSE: Duration = Duration::from_millis(160);
const COOLDOWN: Duration = Duration::from_millis(1500);

impl Axis {
    fn add(&mut self, d: f64, now: Instant) -> bool {
        if d == 0. {
            return false;
        }
        if self.direction == 0. {
            self.direction = d.signum();
            self.starts[0] = Some(now);
        }
        if d * self.direction > 0. {
            self.distance += d.abs() - self.backwards;
            self.backwards = 0.;
            self.reversal = None;
        } else {
            self.reversal.get_or_insert(now);
            self.backwards += d.abs();
            if self.backwards < 16. {
                return false;
            }
            if self.distance < MIN_STROKE {
                self.starts.fill(None);
            }
            self.starts.rotate_right(1);
            self.starts[0] = self.reversal.take();
            self.direction = -self.direction;
            self.distance = self.backwards;
            self.backwards = 0.;
        }
        self.distance >= MIN_STROKE
            && self.starts[5].is_some_and(|t| now.duration_since(t) <= SHAKE_WINDOW)
    }
}

impl Shake {
    fn sample(&mut self, dx: f64, dy: f64, now: Instant) -> bool {
        if self.cooldown.is_some_and(|t| now < t) {
            return false;
        }
        if self
            .last_motion
            .is_some_and(|s| now.duration_since(s) > MAX_PAUSE)
        {
            *self = Self::default();
        }
        self.last_motion = Some(now);
        if self.x.add(dx, now) || self.y.add(dy, now) {
            self.cooldown = Some(now + COOLDOWN);
            return true;
        }
        false
    }

    pub(crate) fn movement(&mut self, dx: f64, dy: f64) {
        if !ENABLED.load(Ordering::Relaxed) {
            *self = Self::default();
            return;
        }
        if self.sample(dx, dy, Instant::now()) {
            let id = GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            #[cfg(windows)]
            win::show(id);
            #[cfg(target_os = "macos")]
            mac::show(id);
        }
    }
}

const FRAME: Duration = Duration::from_millis(16);
const LIFE: f64 = 0.78;
const DOTS: usize = 10;
struct Trail {
    id: usize,
    start: Instant,
    points: [Point; DOTS],
}
impl Trail {
    fn new(id: usize, pos: Point) -> Self {
        Self {
            id,
            start: Instant::now(),
            points: [pos; DOTS],
        }
    }
    fn step(&mut self, pos: Point, mut circle: impl FnMut(usize, Point, f64, f64)) -> bool {
        let t = self.start.elapsed().as_secs_f64() / LIFE;
        if t >= 1. || self.id != GENERATION.load(Ordering::Relaxed) {
            return false;
        }
        let fade = ((1. - t) * 3.).min(1.);
        for i in (0..DOTS).rev() {
            let d = Point::new(self.points[i].x - pos.x, self.points[i].y - pos.y);
            let weight = 1. - i as f64 / DOTS as f64;
            let a = if d.x.hypot(d.y) > 16. {
                weight * fade * 0.86
            } else {
                0.
            };
            circle(i, d, 2. + weight * 5., a);
        }
        self.points.rotate_right(1);
        self.points[0] = pos;
        let phase = (t * 2.).fract();
        circle(
            DOTS,
            Point::default(),
            18. + 32. * phase,
            fade * (1. - phase),
        );
        circle(DOTS + 1, Point::default(), 17. + 2. * (t * 12.).sin(), fade);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignore_small_or_slow_shakes_and_limit_retriggers() {
        let start = Instant::now();
        let shake = |s: &mut Shake, offset, step, distance: f64| {
            [
                distance, -distance, distance, -distance, distance, -distance,
            ]
            .into_iter()
            .enumerate()
            .any(|(i, d)| {
                s.sample(
                    d,
                    0.,
                    start + Duration::from_millis(offset + i as u64 * step),
                )
            })
        };
        assert!(!shake(&mut Shake::default(), 0, 90, 110.));
        assert!(!shake(&mut Shake::default(), 0, 145, 150.));
        let mut s = Shake::default();
        assert!(shake(&mut s, 0, 90, 150.));
        assert!(!shake(&mut s, 1300, 90, 150.));
        assert!(shake(&mut s, 2000, 90, 150.));
    }

    #[test]
    fn pause_breaks_a_shake_even_inside_the_window() {
        let mut s = Shake::default();
        let start = Instant::now();
        for (i, ms) in [0, 50, 100, 320, 370, 420].into_iter().enumerate() {
            let dx = if i % 2 == 0 { 150. } else { -150. };
            assert!(!s.sample(dx, 0., start + Duration::from_millis(ms)));
        }
    }

    #[test]
    fn two_large_round_trips_or_interrupted_strokes_do_not_trigger() {
        let mut s = Shake::default();
        let start = Instant::now();
        for (i, dx) in [300., -300., 300., -300., 40., -300., 300., -300., 300.]
            .into_iter()
            .enumerate()
        {
            assert!(!s.sample(dx, 0., start + Duration::from_millis(i as u64 * 65)));
        }
    }

    #[test]
    fn only_repeated_quick_reversals_trigger() {
        let mut s = Shake::default();
        let start = Instant::now();
        for i in 0..60 {
            assert!(!s.sample(
                30.,
                (-1f64).powi(i) * 3.,
                start + Duration::from_millis(i as u64 * 6)
            ));
        }
        let mut s = Shake::default();
        for i in 0..8 {
            assert!(!s.sample(
                0.,
                (-1f64).powi(i) * 90.,
                start + Duration::from_millis(i as u64 * 300)
            ));
        }
        for vertical in [false, true] {
            let mut s = Shake::default();
            let mut hits = 0;
            for i in 0..80 {
                let d = 14. * (-1f64).powi(i / 10);
                let (x, y) = if vertical { (0., d) } else { (d, 0.) };
                hits += s.sample(x, y, start + Duration::from_millis(i as u64 * 7)) as u8;
            }
            assert_eq!(hits, 1);
        }
    }
}
