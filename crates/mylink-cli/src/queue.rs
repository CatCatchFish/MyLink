//! Single-consumer FIFO. Merge only compatible, adjacent motion or wheel events.
use mylink_protocol::WireMessage::{self, *};
use std::{collections::VecDeque, sync::Mutex};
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
pub struct InputQueue {
    items: Mutex<VecDeque<WireMessage>>,
    ready: Notify,
}

impl InputQueue {
    pub fn push(&self, msg: WireMessage) -> anyhow::Result<()> {
        let mut q = self.items.lock().unwrap();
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
        ) = (q.back_mut(), &msg)
        {
            if epoch == e {
                *x = *nx;
                *y = *ny;
                *dx += mx;
                *dy += my;
                return Ok(());
            }
        }
        if let (
            Some(Scroll { epoch, dx, dy }),
            Scroll {
                epoch: e,
                dx: x,
                dy: y,
            },
        ) = (q.back_mut(), &msg)
        {
            // Never cancel reversals or combine horizontal with vertical input.
            if epoch == e && same_scroll_direction((*dx, *dy), (*x, *y)) {
                *dx += x;
                *dy += y;
                return Ok(());
            }
        }
        anyhow::ensure!(q.len() < LIMIT, "input queue saturated");
        q.push_back(msg);
        // Also wake a paced consumer when a click/key follows a move.
        if q.len() <= 2 {
            self.ready.notify_one();
        }
        Ok(())
    }

    #[cfg(any(windows, test))]
    pub fn drain_into(&self, batch: &mut Vec<WireMessage>) {
        batch.extend(self.items.lock().unwrap().drain(..));
    }

    pub fn reset(&self, release: bool) {
        let mut q = self.items.lock().unwrap();
        q.clear();
        if release {
            q.push_back(FocusLeave { epoch: 0 });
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
                let mut q = self.items.lock().unwrap();
                let delay = match q.front() {
                    Some(PointerMove { .. }) => move_due,
                    Some(Key {
                        pressed: false,
                        code,
                        ..
                    }) if !code.is_modifier() => release_due,
                    _ => None,
                }
                .filter(|t| q.len() == 1 && *t > Instant::now());
                if delay.is_none() {
                    if let Some(msg) = q.pop_front() {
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
