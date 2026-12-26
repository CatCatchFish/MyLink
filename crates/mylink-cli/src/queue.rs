//! Single-consumer FIFO. Merge only compatible, adjacent motion or wheel events.
use mylink_protocol::WireMessage::{self, *};
use std::{collections::VecDeque, sync::Mutex, time::Duration};
use tokio::{
    sync::Notify,
    time::{sleep_until, Instant},
};

const LIMIT: usize = 256;

pub(crate) fn same_scroll_direction(a: (f64, f64), b: (f64, f64)) -> bool {
    let aligned = |v: f64, w: f64| (v == 0. && w == 0.) || (v > 0. && w > 0.) || (v < 0. && w < 0.);
    aligned(a.0, b.0) && aligned(a.1, b.1)
}

#[derive(Default)]
struct State {
    items: VecDeque<WireMessage>,
    last_move_bucket: Option<Instant>,
}

pub struct InputQueue {
    state: Mutex<State>,
    ready: Notify,
    focus_ready: Notify,
    action_ready: Notify,
    /// Optional sub-batch bucketing window for PointerMove waypoints.
    /// `None` coalesces all adjacent moves into one; `Some(Duration::ZERO)` keeps
    /// up to `max_trailing_moves` distinct received waypoints before coalescing.
    move_bucket: Option<Duration>,
    max_trailing_moves: usize,
}

impl Default for InputQueue {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            ready: Notify::new(),
            focus_ready: Notify::new(),
            action_ready: Notify::new(),
            move_bucket: None,
            max_trailing_moves: 1,
        }
    }
}

impl InputQueue {
    pub fn with_move_bucket(bucket: Duration, max_trailing_moves: usize) -> Self {
        Self {
            state: Mutex::new(State::default()),
            ready: Notify::new(),
            focus_ready: Notify::new(),
            action_ready: Notify::new(),
            move_bucket: Some(bucket),
            max_trailing_moves: max_trailing_moves.max(1),
        }
    }

    pub fn push(&self, msg: WireMessage) -> anyhow::Result<()> {
        let mut st = self.state.lock().unwrap();
        let now = self.move_bucket.map(|_| Instant::now());
        let split_move = if let (Some(bucket), PointerMove { epoch: e, .. }) =
            (self.move_bucket, &msg)
        {
            let trailing = st
                .items
                .iter()
                .rev()
                .take_while(|m| matches!(m, PointerMove { epoch, .. } if epoch == e))
                .count();
            let due = bucket.is_zero()
                || st
                    .last_move_bucket
                    .is_none_or(|t| now.unwrap().saturating_duration_since(t) >= bucket);
            trailing > 0 && trailing < self.max_trailing_moves && st.items.len() < LIMIT / 2 && due
        } else {
            false
        };

        if !split_move {
            if let (
                Some(PointerMove {
                    epoch,
                    x,
                    y,
                    dx,
                    dy,
                }),
                PointerMove {
                    epoch: e,
                    x: nx,
                    y: ny,
                    dx: mx,
                    dy: my,
                },
            ) = (st.items.back_mut(), &msg)
            {
                if epoch == e {
                    *x = *nx;
                    *y = *ny;
                    *dx += mx;
                    *dy += my;
                    return Ok(());
                }
            }
        }
        if let (
            Some(Scroll { epoch, dx, dy }),
            Scroll {
                epoch: e,
                dx: x,
                dy: y,
            },
        ) = (st.items.back_mut(), &msg)
        {
            // Never cancel reversals or combine horizontal with vertical input.
            if epoch == e && same_scroll_direction((*dx, *dy), (*x, *y)) {
                *dx += x;
                *dy += y;
                return Ok(());
            }
        }
        anyhow::ensure!(st.items.len() < LIMIT, "input queue saturated");
        if matches!(msg, PointerMove { .. }) {
            st.last_move_bucket = now;
        }
        if matches!(msg, FocusEnter { .. } | FocusLeave { .. }) {
            self.focus_ready.notify_one();
        }
        if matches!(msg, Key { .. } | Button { .. } | Scroll { .. }) {
            self.action_ready.notify_one();
        }
        st.items.push_back(msg);
        // Also wake a paced consumer when a click/key follows a move.
        if st.items.len() <= 2 {
            self.ready.notify_one();
        }
        Ok(())
    }

    // Keep the FIFO intact: an early write includes moves preceding a click.
    // A stale notification from a previous batch must not accelerate motion.
    #[cfg(any(windows, test))]
    pub async fn wait_for_action(&self, earliest: Instant) {
        loop {
            self.action_ready.notified().await;
            if self
                .state
                .lock()
                .unwrap()
                .items
                .iter()
                .any(|m| matches!(m, Key { .. } | Button { .. } | Scroll { .. }))
            {
                sleep_until(earliest).await;
                return;
            }
        }
    }

    // Interrupt pacing without dequeuing out of order. A notification may
    // belong to a focus change already included in the previous write.
    #[cfg(any(windows, test))]
    pub async fn wait_for_focus(&self) {
        loop {
            self.focus_ready.notified().await;
            if self
                .state
                .lock()
                .unwrap()
                .items
                .iter()
                .any(|m| matches!(m, FocusEnter { .. } | FocusLeave { .. }))
            {
                return;
            }
        }
    }

    #[cfg(any(windows, test))]
    pub fn drain_into(&self, batch: &mut Vec<WireMessage>) {
        let mut st = self.state.lock().unwrap();
        batch.extend(st.items.drain(..));
        st.last_move_bucket = None;
    }

    /// Pops any immediately-available consecutive `PointerMove` waypoints for the same epoch.
    #[cfg(any(target_os = "macos", test))]
    pub fn drain_adjacent_moves(&self, target_epoch: u64, out: &mut Vec<WireMessage>) {
        let mut st = self.state.lock().unwrap();
        while matches!(
            st.items.front(),
            Some(PointerMove { epoch, .. }) if *epoch == target_epoch
        ) {
            out.push(st.items.pop_front().unwrap());
        }
    }

    pub fn reset(&self, release: bool) {
        let mut st = self.state.lock().unwrap();
        st.items.clear();
        st.last_move_bucket = None;
        if release {
            st.items.push_back(FocusLeave { epoch: 0 });
            self.ready.notify_one();
        }
    }

    // Cancel safe. A deadline only delays a lone move, never a click or key.
    #[cfg(any(target_os = "macos", test))]
    pub async fn next(&self, deadline: Option<Instant>) -> WireMessage {
        self.next_for_send(deadline, None).await
    }

    pub async fn next_for_send(
        &self,
        move_due: Option<Instant>,
        release_due: Option<Instant>,
    ) -> WireMessage {
        loop {
            let wait_until = {
                let mut st = self.state.lock().unwrap();
                let delay = match st.items.front() {
                    Some(PointerMove { .. }) => move_due,
                    Some(Key {
                        pressed: false,
                        code,
                        ..
                    }) if !code.is_modifier() => release_due,
                    _ => None,
                }
                .filter(|t| st.items.len() == 1 && *t > Instant::now());
                if delay.is_none() {
                    if let Some(msg) = st.items.pop_front() {
                        if st.items.is_empty() {
                            st.last_move_bucket = None;
                        }
                        return msg;
                    }
                }
                delay
            };
            if let Some(t) = wait_until {
                tokio::select! { _ = sleep_until(t) => (), _ = self.ready.notified() => () }
            } else {
                self.ready.notified().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn movement(x: f64) -> WireMessage {
        PointerMove {
            epoch: 1,
            x,
            y: 0.,
            dx: 1.,
            dy: 0.,
        }
    }

    #[tokio::test]
    async fn scroll_interrupts_pacing_in_fifo_order() {
        let q = InputQueue::default();
        let wheel = Scroll {
            epoch: 1,
            dx: 0.,
            dy: 1.,
        };
        q.push(movement(9.)).unwrap();
        q.push(wheel.clone()).unwrap();
        tokio::time::timeout(
            Duration::from_millis(200),
            q.wait_for_action(Instant::now()),
        )
        .await
        .unwrap();
        assert_eq!(q.next(None).await, movement(9.));
        assert_eq!(q.next(None).await, wheel);
    }

    #[tokio::test]
    async fn button_interrupts_long_batches_without_overtaking_motion() {
        let q = InputQueue::default();
        let click = Button {
            epoch: 1,
            button: mylink_core::MouseButton::Left,
            pressed: true,
        };
        q.push(movement(12.)).unwrap();
        q.push(click.clone()).unwrap();
        let floor = Instant::now() + Duration::from_millis(8);
        tokio::time::timeout(Duration::from_millis(300), q.wait_for_action(floor))
            .await
            .unwrap();
        assert!(Instant::now() >= floor);
        let mut batch = Vec::new();
        q.drain_into(&mut batch);
        assert_eq!(batch, vec![movement(12.), click.clone()]);
        q.push(click).unwrap();
        q.drain_into(&mut batch);
        q.push(movement(20.)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(15), q.wait_for_action(floor))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn focus_interrupts_pacing_without_overtaking_the_last_move() {
        let q = InputQueue::default();
        q.push(movement(0.)).unwrap();
        q.push(FocusLeave { epoch: 2 }).unwrap();
        tokio::time::timeout(Duration::from_millis(50), q.wait_for_focus())
            .await
            .unwrap();
        assert_eq!(q.next(None).await, movement(0.));
        assert_eq!(q.next(None).await, FocusLeave { epoch: 2 });
    }

    #[tokio::test]
    async fn motion_is_bounded_and_cannot_overtake_clicks() {
        let q = InputQueue::default();
        for i in 1..=10000 {
            q.push(movement(i as f64)).unwrap();
        }
        let click = Button {
            epoch: 1,
            button: mylink_core::MouseButton::Left,
            pressed: true,
        };
        q.push(click.clone()).unwrap();
        q.push(movement(10.)).unwrap();
        assert_eq!(
            q.next(Some(Instant::now() + std::time::Duration::from_secs(1)))
                .await,
            PointerMove {
                epoch: 1,
                x: 10000.,
                y: 0.,
                dx: 10000.,
                dy: 0.
            }
        );
        assert_eq!(q.next(None).await, click);
        assert_eq!(q.next(None).await, movement(10.));
    }

    #[tokio::test]
    async fn bucketed_queue_preserves_bounded_waypoints_and_drains_adjacent() {
        let q = InputQueue::with_move_bucket(Duration::ZERO, 4);
        for i in 1..=10 {
            q.push(movement(i as f64)).unwrap();
        }
        let first = q.next(None).await;
        let mut rest = Vec::new();
        q.drain_adjacent_moves(1, &mut rest);
        // 4 total waypoints kept; the remaining 6 merged into the 4th waypoint.
        assert_eq!(rest.len(), 3);
        assert_eq!(first, movement(1.));
        assert_eq!(
            rest[2],
            PointerMove {
                epoch: 1,
                x: 10.,
                y: 0.,
                dx: 7.,
                dy: 0.
            }
        );
    }

    #[tokio::test]
    async fn reset_discards_backlog_before_new_session() {
        let q = InputQueue::default();
        for _ in 0..LIMIT {
            q.push(FocusLeave { epoch: 4 }).unwrap();
        }
        assert!(q.push(movement(1.)).is_err());
        q.reset(true);
        q.push(movement(2.)).unwrap();
        assert_eq!(q.next(None).await, FocusLeave { epoch: 0 });
        assert_eq!(q.next(None).await, movement(2.));
    }

    #[tokio::test]
    async fn later_key_wakes_a_held_release_without_reordering() {
        let q = InputQueue::default();
        let up = Key {
            epoch: 1,
            code: mylink_core::KeyCode::keyboard(4),
            pressed: false,
        };
        let down = Key {
            epoch: 1,
            code: mylink_core::KeyCode::keyboard(5),
            pressed: true,
        };
        q.push(up.clone()).unwrap();
        let limit = Instant::now() + std::time::Duration::from_secs(2);
        let waiter = q.next_for_send(None, Some(limit));
        tokio::pin!(waiter);
        tokio::select! {
            biased;
            _=&mut waiter=>panic!("release used early send"),
            _=tokio::task::yield_now()=>{}
        }
        q.push(down.clone()).unwrap();
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_millis(200), waiter)
                .await
                .unwrap(),
            up
        );
        assert_eq!(q.next(None).await, down);
    }

    #[tokio::test]
    async fn wheel_merges_only_same_direction_and_epoch() {
        let q = InputQueue::default();
        let wheel = |epoch, dy| Scroll { epoch, dx: 0., dy };
        for m in [wheel(1, 0.25), wheel(1, 0.75), wheel(1, -1.), wheel(2, -2.)] {
            q.push(m).unwrap();
        }
        for m in [wheel(1, 1.), wheel(1, -1.), wheel(2, -2.)] {
            assert_eq!(q.next(None).await, m);
        }
    }
}
