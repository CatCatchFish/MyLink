//! Keep the Windows center warp out of relative movement during focus entry.
use mylink_core::Point;
use std::cell::Cell;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Parking(Cell<Option<(Point, Point, Instant)>>);

impl Parking {
    pub(super) fn begin(&self, from: Point, to: Point, now: Instant) {
        self.0.set(Some((from, to, now + Duration::from_millis(24))));
    }

    pub(super) fn sample_origin(&self, cursor: Point, sample: Point) -> Point {
        let Some((from, to, until)) = self.0.get() else {
            return cursor;
        };
        if Instant::now() >= until {
            self.0.set(None);
            return cursor;
        }
        // Correct only an unmistakable switch between the two baselines.
        // Ordinary fast movement elsewhere must not be clipped.
        let distance = |a: Point, b: Point| (a.x - b.x).abs().max((a.y - b.y).abs());
        if distance(from, to) >= 256. {
            if distance(cursor, to) <= 1. && distance(sample, from) <= 64. {
                return from;
            }
            if distance(cursor, from) <= 1. && distance(sample, to) <= 64. {
                return to;
            }
        }
        cursor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_coordinates_do_not_add_half_a_screen() {
        let park = Parking::default();
        let center = Point::new(1280., 720.);
        for edge in [
            Point::new(0., 700.),
            Point::new(2559., 680.),
            Point::new(1220., 0.),
            Point::new(1240., 1439.),
        ] {
            park.begin(edge, center, Instant::now());
            for (current, origin) in [(center, edge), (edge, center), (center, center)] {
                let sample = Point::new(origin.x - 8., origin.y + 5.);
                assert_eq!(park.sample_origin(current, sample), origin);
            }
            let fast = Point::new(630., 310.);
            assert_eq!(park.sample_origin(center, fast), center);
            park.begin(edge, center, Instant::now() - Duration::from_secs(1));
            assert_eq!(park.sample_origin(center, edge), center);
        }
    }
}
