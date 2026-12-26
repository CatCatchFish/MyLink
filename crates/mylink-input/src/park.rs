//! Keep the Windows center warp out of relative movement during focus entry.
use mylink_core::Point;
use std::cell::Cell;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Parking(Cell<Option<(Point, Point, Instant)>>);

impl Parking {
    pub(super) fn begin(&self, from: Point, to: Point, now: Instant) {
        self.0
            .set(Some((from, to, now + Duration::from_millis(24))));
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
        let separation = distance(from, to);
        if separation >= 256. {
            if distance(cursor, to) <= 1. {
                // A queued outward move may already be beyond the old edge.
                // Extend the radius only away from the park point, never for
                // a legitimate fast move from the center toward the edge.
                let outward = (sample.x - from.x) * (from.x - to.x)
                    + (sample.y - from.y) * (from.y - to.y)
                    > 0.;
                let radius = if outward {
                    (separation / 4.).clamp(64., 256.)
                } else {
                    64.
                };
                if distance(sample, from) <= radius {
                    tracing::debug!("Corrected pre-park pointer sample at focus entry");
                    return from;
                }
            }
            if distance(cursor, from) <= 1. && distance(sample, to) <= 64. {
                return to;
            }
        }
        cursor
    }
}

/// Local moves are passed through to Windows, so changing a computed
/// delta cannot correct a queued absolute sample from the old park point.
#[derive(Default)]
pub(super) struct ReturnGuard(Cell<Option<(Point, Point, Instant)>>);

impl ReturnGuard {
    pub(super) fn begin(&self, park: Point, edge: Point, now: Instant) {
        self.0
            .set(Some((park, edge, now + Duration::from_millis(24))));
    }

    pub(super) fn stale(&self, cursor: Point, sample: Point) -> bool {
        let Some((park, edge, until)) = self.0.get() else {
            return false;
        };
        let distance = |a: Point, b: Point| (a.x - b.x).abs().max((a.y - b.y).abs());
        let separation = distance(park, edge);
        if Instant::now() >= until || separation < 256. || distance(cursor, edge) > 64. {
            self.0.set(None);
            return false;
        }
        if distance(sample, park) <= (separation / 6.).clamp(48., 160.) {
            return true;
        }
        // Once a genuine movement starts, even a fast sweep through
        // the center must be handled normally. A warp echo is not motion.
        if distance(sample, edge) > 1. {
            self.0.set(None);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_rejects_queued_park_samples_but_passes_edge_motion() {
        let guard = ReturnGuard::default();
        let park = Point::new(1280., 720.);
        for edge in [
            Point::new(0., 700.),
            Point::new(2559., 680.),
            Point::new(1200., 0.),
            Point::new(1000., 1439.),
            Point::new(-1920., -100.),
        ] {
            guard.begin(park, edge, Instant::now());
            assert!(!guard.stale(edge, edge));
            assert!(guard.stale(edge, park));
            assert!(guard.stale(edge, Point::new(1360., 712.)));
            assert!(!guard.stale(edge, Point::new(edge.x + 5., edge.y + 3.)));
            assert!(!guard.stale(edge, park));
            guard.begin(park, edge, Instant::now() - Duration::from_secs(1));
            assert!(!guard.stale(edge, park));
            guard.begin(park, edge, Instant::now());
            assert!(!guard.stale(edge, Point::new(600., 310.)));
        }
    }

    #[test]
    fn fast_outward_sample_keeps_only_the_real_delta() {
        let park = Parking::default();
        let center = Point::new(1280., 720.);
        let edge = Point::new(0., 700.);
        park.begin(edge, center, Instant::now());
        // A queued pre-warp sample beyond the old left edge.
        let sample = Point::new(-96., 704.);
        assert_eq!(park.sample_origin(center, sample), edge);
        // A fast move from the center toward the edge is still real input.
        assert_eq!(park.sample_origin(center, Point::new(96., 704.)), center);
    }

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
