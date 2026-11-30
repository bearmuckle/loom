//! Client-side bound on how many requests one pipelined connection sends at
//! once.
//!
//! A remote listener runs at most [`DEFAULT_MAX_IN_FLIGHT_REQUESTS`] ordinary
//! and [`DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS`] control requests per
//! connection and refuses the rest with `ErrorCode::Backpressure`. The browser
//! transport pipelines every request over one socket, so a busy view (event
//! polling, model refreshes, session loads) used to cross that bound and see
//! requests refused. The gate holds a request locally until a slot is free, so
//! it waits instead of failing. Control and interrupt requests use their own
//! pool, so queued ordinary requests never delay an interrupt.

use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use futures_channel::oneshot;
use loom_protocol::{
    ClientRequest, DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS, DEFAULT_MAX_IN_FLIGHT_REQUESTS,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Class {
    Ordinary,
    Control,
}

impl Class {
    fn of(request: &ClientRequest) -> Self {
        if request.is_control_or_interrupt() {
            Self::Control
        } else {
            Self::Ordinary
        }
    }
}

struct Pool {
    limit: usize,
    in_flight: usize,
    waiters: VecDeque<oneshot::Sender<RequestPermit>>,
}

impl Pool {
    fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            in_flight: 0,
            waiters: VecDeque::new(),
        }
    }
}

struct GateState {
    ordinary: Pool,
    control: Pool,
}

impl GateState {
    fn pool(&mut self, class: Class) -> &mut Pool {
        match class {
            Class::Ordinary => &mut self.ordinary,
            Class::Control => &mut self.control,
        }
    }
}

/// Per-connection in-flight request bound.
#[derive(Clone)]
pub(crate) struct RequestGate {
    state: Rc<RefCell<GateState>>,
}

impl Default for RequestGate {
    fn default() -> Self {
        Self::new(
            DEFAULT_MAX_IN_FLIGHT_REQUESTS,
            DEFAULT_MAX_IN_FLIGHT_CONTROL_REQUESTS,
        )
    }
}

impl RequestGate {
    pub(crate) fn new(max_ordinary: usize, max_control: usize) -> Self {
        Self {
            state: Rc::new(RefCell::new(GateState {
                ordinary: Pool::new(max_ordinary),
                control: Pool::new(max_control),
            })),
        }
    }

    /// Waits for a slot for `request`. The slot is held until the returned
    /// permit is dropped, which hands it to the oldest waiter first.
    pub(crate) async fn admit(&self, request: &ClientRequest) -> RequestPermit {
        let class = Class::of(request);
        let receiver = {
            let mut state = self.state.borrow_mut();
            let pool = state.pool(class);
            if pool.in_flight < pool.limit {
                pool.in_flight += 1;
                return RequestPermit {
                    state: Rc::clone(&self.state),
                    class,
                };
            }
            let (sender, receiver) = oneshot::channel();
            pool.waiters.push_back(sender);
            receiver
        };
        match receiver.await {
            Ok(permit) => permit,
            // The sender is only dropped with the gate itself, and the gate
            // lives as long as this future borrows it.
            Err(_) => unreachable!("request gate dropped a waiter"),
        }
    }

    #[cfg(test)]
    fn in_flight(&self, request: &ClientRequest) -> usize {
        self.state.borrow_mut().pool(Class::of(request)).in_flight
    }
}

/// One reserved in-flight slot. Dropping it frees the slot.
pub(crate) struct RequestPermit {
    state: Rc<RefCell<GateState>>,
    class: Class,
}

impl Drop for RequestPermit {
    fn drop(&mut self) {
        let mut permit = RequestPermit {
            state: Rc::clone(&self.state),
            class: self.class,
        };
        loop {
            let waiter = self.state.borrow_mut().pool(self.class).waiters.pop_front();
            let Some(waiter) = waiter else {
                // No one waits: release the slot. `permit` must not run this
                // drop again, so it is forgotten after the count is lowered.
                self.state.borrow_mut().pool(self.class).in_flight -= 1;
                std::mem::forget(permit);
                return;
            };
            // Hand the slot over without releasing it. A waiter that gave up
            // returns the permit, and the next one is tried. A waiter that
            // gave up after the hand-over drops the permit, which frees the
            // slot through this same path.
            match waiter.send(permit) {
                Ok(()) => return,
                Err(returned) => permit = returned,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{future::Future, pin::pin, task::Poll};

    use loom_protocol::{ControlRequest, RunRequest};

    use super::*;

    fn ordinary() -> ClientRequest {
        ClientRequest::Session(loom_protocol::SessionRequest::GetAgentSession {
            session_id: loom_core::AgentSessionId::new(),
        })
    }

    fn control() -> ClientRequest {
        ClientRequest::Control(ControlRequest::DiscoverCapabilities)
    }

    fn poll_once<F: Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
        let waker = std::task::Waker::noop();
        future.poll(&mut std::task::Context::from_waker(waker))
    }

    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        match poll_once(future.as_mut()) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("future was not ready"),
        }
    }

    #[test]
    fn requests_past_the_limit_wait_and_resume_in_order() {
        let gate = RequestGate::new(2, 1);
        let first = ready(gate.admit(&ordinary()));
        let second = ready(gate.admit(&ordinary()));
        let third_request = ordinary();
        let fourth_request = ordinary();
        let mut third = pin!(gate.admit(&third_request));
        let mut fourth = pin!(gate.admit(&fourth_request));
        assert!(poll_once(third.as_mut()).is_pending());
        assert!(poll_once(fourth.as_mut()).is_pending());

        drop(first);
        assert_eq!(gate.in_flight(&ordinary()), 2);
        assert!(poll_once(fourth.as_mut()).is_pending());
        let Poll::Ready(third) = poll_once(third.as_mut()) else {
            panic!("the oldest waiter gets the freed slot");
        };

        drop(second);
        let Poll::Ready(fourth) = poll_once(fourth.as_mut()) else {
            panic!("the next waiter gets the next slot");
        };
        drop(third);
        drop(fourth);
        assert_eq!(gate.in_flight(&ordinary()), 0);
    }

    #[test]
    fn control_requests_do_not_wait_behind_ordinary_ones() {
        let gate = RequestGate::new(1, 1);
        let _busy = ready(gate.admit(&ordinary()));
        let interrupt = ClientRequest::Run(RunRequest::InterruptAgentRun {
            run_id: loom_core::RunId::new(),
        });
        let permit = ready(gate.admit(&interrupt));
        assert_eq!(gate.in_flight(&control()), 1);
        drop(permit);
        assert_eq!(gate.in_flight(&control()), 0);
    }

    #[test]
    fn an_abandoned_waiter_does_not_leak_its_slot() {
        let gate = RequestGate::new(1, 1);
        let held = ready(gate.admit(&ordinary()));
        let gone_request = ordinary();
        let next_request = ordinary();
        {
            let mut gone = Box::pin(gate.admit(&gone_request));
            assert!(poll_once(gone.as_mut()).is_pending());
        }
        let mut next = pin!(gate.admit(&next_request));
        assert!(poll_once(next.as_mut()).is_pending());
        drop(held);
        let Poll::Ready(next) = poll_once(next.as_mut()) else {
            panic!("the slot skips the abandoned waiter");
        };
        drop(next);
        assert_eq!(gate.in_flight(&ordinary()), 0);

        // A waiter abandoned after the hand-over frees the slot too.
        let held = ready(gate.admit(&ordinary()));
        let late_request = ordinary();
        let mut late = Box::pin(gate.admit(&late_request));
        assert!(poll_once(late.as_mut()).is_pending());
        drop(held);
        drop(late);
        assert_eq!(gate.in_flight(&ordinary()), 0);
    }

    #[test]
    fn the_default_matches_the_listener_defaults() {
        let gate = RequestGate::default();
        let permits: Vec<_> = (0..DEFAULT_MAX_IN_FLIGHT_REQUESTS)
            .map(|_| ready(gate.admit(&ordinary())))
            .collect();
        let extra = ordinary();
        let mut extra = pin!(gate.admit(&extra));
        assert!(poll_once(extra.as_mut()).is_pending());
        drop(permits);
        assert!(poll_once(extra.as_mut()).is_ready());
    }
}
