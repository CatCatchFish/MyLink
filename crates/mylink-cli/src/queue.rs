//! Single consumer FIFO. Only adjacent moves from the same focus may merge.
use mylink_protocol::WireMessage::{self, *};
use std::{collections::VecDeque, sync::Mutex};
use tokio::{
    sync::Notify,
    time::{sleep_until, Instant},
};

const LIMIT: usize = 256;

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
    pub async fn next(&self, deadline: Option<Instant>) -> WireMessage {
        loop {
            let wait_until = {
                let mut q = self.items.lock().unwrap();
                let delay = deadline.filter(|t| {
                    q.len() == 1
                        && matches!(q.front(), Some(PointerMove { .. }))
                        && *t > Instant::now()
                });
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
}
