//! Python module: `orchestrator/limiter.py`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::models::Gauge;

pub const KEEPS_UP: f64 = 0.85;
pub const FALLS_BEHIND: f64 = 0.7;
pub const MIN_TOKENS: i64 = 20;
pub const QUEUED: f64 = 30.0;

/// Tokens per second of one streamed answer, or None if it was too short to tell.
pub fn speed_of(first_token: f64, seconds: f64, tokens: i64) -> Option<f64> {
    let busy = if first_token > QUEUED {
        seconds
    } else {
        seconds - first_token
    };
    if tokens >= MIN_TOKENS && busy > 0.05 {
        Some(tokens as f64 / busy)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrantState {
    Waiting,
    Granted,
    Done,
}

struct Waiter {
    id: u64,
    sender: oneshot::Sender<()>,
    state: Rc<Cell<GrantState>>,
}

struct Registration<'a> {
    limiter: &'a SpeedLimiter,
    id: u64,
    state: Rc<Cell<GrantState>>,
    armed: bool,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.state.get() == GrantState::Granted {
            self.limiter.in_flight.set(self.limiter.in_flight.get() - 1);
            self.limiter.notify_all();
        } else {
            let mut queue = self.limiter.queue.lock().expect("limiter queue");
            if let Some(index) = queue.iter().position(|waiter| waiter.id == self.id) {
                queue.remove(index);
            }
        }
    }
}

struct WaitingCount<'a> {
    limiter: &'a SpeedLimiter,
}

impl Drop for WaitingCount<'_> {
    fn drop(&mut self) {
        self.limiter.waiting.set(self.limiter.waiting.get() - 1);
    }
}

pub struct Slot<'a> {
    limiter: &'a SpeedLimiter,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.limiter.in_flight.set(self.limiter.in_flight.get() - 1);
        self.limiter.notify_all();
    }
}

pub struct SpeedLimiter {
    pub free: i64,
    pub settle: f64,
    pub cooldown: f64,
    pub clock: Rc<dyn Fn() -> f64>,
    pub limit: Cell<i64>,
    pub in_flight: Cell<i64>,
    pub waiting: Cell<i64>,
    changed: Cell<f64>,
    halved: Cell<f64>,
    blocked_until: Cell<f64>,
    pub short: Cell<bool>,
    recent: RefCell<VecDeque<f64>>,
    normal: RefCell<VecDeque<f64>>,
    queue: Mutex<VecDeque<Waiter>>,
    next_id: Cell<u64>,
}

impl Default for SpeedLimiter {
    fn default() -> Self {
        Self::new(8)
    }
}

impl SpeedLimiter {
    pub fn new(free: i64) -> Self {
        let start = Instant::now();
        let clock: Rc<dyn Fn() -> f64> = Rc::new(move || start.elapsed().as_secs_f64());
        Self::with_options(free, 10.0, 20.0, clock)
    }

    pub fn with_clock(self, clock: impl Fn() -> f64 + 'static) -> Self {
        let clock: Rc<dyn Fn() -> f64> = Rc::new(clock);
        let changed = clock();
        Self {
            clock,
            changed: Cell::new(changed),
            ..self
        }
    }

    pub fn with_options(
        free: i64,
        settle: f64,
        cooldown: f64,
        clock: Rc<dyn Fn() -> f64>,
    ) -> Self {
        let changed = clock();
        Self {
            free,
            settle,
            cooldown,
            clock,
            limit: Cell::new(free),
            in_flight: Cell::new(0),
            waiting: Cell::new(0),
            changed: Cell::new(changed),
            halved: Cell::new(f64::NEG_INFINITY),
            blocked_until: Cell::new(0.0),
            short: Cell::new(false),
            recent: RefCell::new(VecDeque::new()),
            normal: RefCell::new(VecDeque::new()),
            queue: Mutex::new(VecDeque::new()),
            next_id: Cell::new(0),
        }
    }

    pub fn limit(&self) -> i64 {
        self.limit.get()
    }

    pub fn in_flight(&self) -> i64 {
        self.in_flight.get()
    }

    pub fn waiting(&self) -> i64 {
        self.waiting.get()
    }

    fn can_acquire(&self) -> bool {
        self.in_flight.get() < self.limit.get() && (self.clock)() >= self.blocked_until.get()
    }

    fn notify_all(&self) {
        let mut queue = self.queue.lock().expect("limiter queue");
        while !queue.is_empty() {
            if !self.can_acquire() {
                break;
            }
            let waiter = queue.pop_front().expect("front waiter");
            if waiter.sender.is_closed() {
                continue;
            }
            self.in_flight.set(self.in_flight.get() + 1);
            waiter.state.set(GrantState::Granted);
            if waiter.sender.send(()).is_err() {
                self.in_flight.set(self.in_flight.get() - 1);
                waiter.state.set(GrantState::Waiting);
                break;
            }
        }
    }

    pub async fn slot(&self) -> Slot<'_> {
        self.waiting.set(self.waiting.get() + 1);
        let _waiting = WaitingCount { limiter: self };
        loop {
            let id;
            let receiver;
            let state;
            {
                let mut queue = self.queue.lock().expect("limiter queue");
                if self.can_acquire() {
                    self.in_flight.set(self.in_flight.get() + 1);
                    drop(queue);
                    return Slot { limiter: self };
                }
                self.short.set(true);
                id = self.next_id.get();
                self.next_id.set(id + 1);
                let (sender, waiting) = oneshot::channel();
                receiver = waiting;
                state = Rc::new(Cell::new(GrantState::Waiting));
                queue.push_back(Waiter {
                    id,
                    sender,
                    state: state.clone(),
                });
            }
            let mut registration = Registration {
                limiter: self,
                id,
                state: state.clone(),
                armed: true,
            };
            let now = (self.clock)();
            let pause = if self.blocked_until.get() != 0.0 {
                (self.blocked_until.get() - now).max(0.01)
            } else {
                5.0
            };
            let timeout = pause.min(5.0);
            tokio::select! {
                biased;
                result = receiver => {
                    if result.is_ok() {
                        state.set(GrantState::Done);
                        registration.armed = false;
                        return Slot { limiter: self };
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs_f64(timeout)) => {
                    if state.get() == GrantState::Granted {
                        state.set(GrantState::Done);
                        registration.armed = false;
                        return Slot { limiter: self };
                    }
                }
            }
            drop(registration);
        }
    }

    pub fn congested(&self, retry_after: Option<f64>) {
        let at = (self.clock)();
        if let Some(retry_after) = retry_after {
            if retry_after != 0.0 {
                let until = at + retry_after.min(600.0);
                if until > self.blocked_until.get() {
                    self.blocked_until.set(until);
                }
            }
        }
        if at - self.halved.get() >= self.cooldown {
            self.halved.set(at);
            self.set(self.limit.get() / 2);
        }
    }

    pub fn answered(&self, speed: Option<f64>, in_flight: i64, seconds: f64) {
        if self.limit.get() < self.free {
            if (self.clock)() - self.changed.get() >= self.settle {
                self.set((self.limit.get() * 2).min(self.free));
            }
            return;
        }
        let Some(speed) = speed else {
            return;
        };
        if (self.clock)() - seconds < self.changed.get() {
            return;
        }
        push_bounded(&mut self.recent.borrow_mut(), speed);
        if in_flight <= self.free {
            push_bounded(&mut self.normal.borrow_mut(), speed);
        }
        let needed = 32_i64.min(4.max(self.limit.get() / 2));
        if (self.recent.borrow().len() as i64) < needed
            || (self.clock)() - self.changed.get() < self.settle
        {
            return;
        }
        let share = {
            let recent = self.recent.borrow();
            let normal = self.normal.borrow();
            if normal.len() >= 4 {
                median_of(&recent).unwrap_or(0.0) / median_of(&normal).unwrap_or(0.0)
            } else {
                0.0
            }
        };
        if share >= KEEPS_UP && self.short.get() {
            let limit = self.limit.get();
            self.set(limit + 1.max(limit / 4));
        } else if share < FALLS_BEHIND && self.limit.get() > self.free {
            let limit = self.limit.get();
            self.set(self.free.max(limit * 3 / 4));
        }
    }

    fn set(&self, limit: i64) {
        self.limit.set(limit.max(1));
        self.changed.set((self.clock)());
        self.short.set(false);
        self.recent.borrow_mut().clear();
    }

    pub fn gauge(&self) -> Gauge {
        Gauge {
            limit: self.limit.get(),
            in_flight: self.in_flight.get(),
            waiting: self.waiting.get(),
            speed: median_of(&self.recent.borrow()),
            normal_speed: median_of(&self.normal.borrow()),
        }
    }
}

fn push_bounded(queue: &mut VecDeque<f64>, value: f64) {
    if queue.len() == 64 {
        queue.pop_front();
    }
    queue.push_back(value);
}

fn median_of(values: &VecDeque<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().copied().collect();
    sorted.sort_by(f64::total_cmp);
    let count = sorted.len();
    Some(if count % 2 == 1 {
        sorted[count / 2]
    } else {
        (sorted[count / 2 - 1] + sorted[count / 2]) / 2.0
    })
}
