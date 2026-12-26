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
    started: Option<Instant>,
    cooldown: Option<Instant>,
}

#[derive(Default)]
struct Axis {
    direction: f64,
    distance: f64,
    backwards: f64,
    strokes: u8,
}

impl Axis {
    fn add(&mut self, d: f64) -> bool {
        if d == 0. {
            return false;
        }
        if self.direction == 0. {
            self.direction = d.signum();
        }
        if d * self.direction > 0. {
            self.distance += d.abs() - self.backwards;
            self.backwards = 0.;
        } else {
            self.backwards += d.abs();
            if self.backwards < 16. {
                return false;
            }
            if self.distance >= 60. {
                self.strokes += 1;
            }
            self.direction = -self.direction;
            self.distance = self.backwards;
            self.backwards = 0.;
        }
        self.strokes >= 3 && self.distance >= 60.
    }
}

impl Shake {
    fn sample(&mut self, dx: f64, dy: f64, now: Instant) -> bool {
        if self.cooldown.is_some_and(|t| now < t) {
            return false;
        }
        if self
            .started
            .is_none_or(|s| now.duration_since(s) > Duration::from_millis(550))
        {
            *self = Self {
                started: Some(now),
                ..Default::default()
            };
        }
        if self.x.add(dx) || self.y.add(dy) {
            self.cooldown = Some(now + Duration::from_millis(1000));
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
                let d = 8. * (-1f64).powi(i / 10);
                let (x, y) = if vertical { (0., d) } else { (d, 0.) };
                hits += s.sample(x, y, start + Duration::from_millis(i as u64 * 7)) as u8;
            }
            assert_eq!(hits, 1);
        }
    }
}
