use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use ai_council::db::Database;
use ai_council::models::{Outcome, now};
use ai_council::orchestrator::limiter::{SpeedLimiter, speed_of};
use ai_council::orchestrator::providers::Providers;
use futures_util::future::join_all;

struct Clock {
    t: Cell<f64>,
}

impl Clock {
    fn new() -> Rc<Self> {
        Rc::new(Clock { t: Cell::new(0.0) })
    }
}

fn limiter_with_clock(free: i64, clock: &Rc<Clock>) -> SpeedLimiter {
    let clock = clock.clone();
    SpeedLimiter::new(free).with_clock(move || clock.t.get())
}

fn serve(
    limiter: &SpeedLimiter,
    clock: &Clock,
    speed: impl Fn(i64) -> Option<f64>,
    demand: i64,
    rounds: usize,
) -> Vec<i64> {
    let mut seen = Vec::new();
    for _ in 0..rounds {
        clock.t.set(clock.t.get() + 15.0);
        let n = limiter.limit.get().min(demand);
        if demand > limiter.limit.get() {
            limiter.short.set(true);
        }
        for _ in 0..n {
            limiter.answered(speed(n), n, 14.0);
        }
        seen.push(limiter.limit.get());
    }
    seen
}

async fn work(limiter: &SpeedLimiter, peak: &Cell<i64>) {
    let _slot = limiter.slot().await;
    if limiter.in_flight.get() > peak.get() {
        peak.set(limiter.in_flight.get());
    }
    tokio::task::yield_now().await;
}

#[tokio::test]
async fn test_never_more_than_the_limit_in_flight() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(3, &clock);
    let peak = Cell::new(0);
    let futures = (0..30).map(|_| work(&limiter, &peak));
    join_all(futures).await;
    assert_eq!(
        (peak.get(), limiter.in_flight.get(), limiter.waiting.get()),
        (3, 0, 0)
    );
}

#[tokio::test]
async fn test_cancelled_waiters_leave_nothing_behind() {
    let clock = Clock::new();
    let limiter = Rc::new(limiter_with_clock(1, &clock));
    let local = tokio::task::LocalSet::new();
    local
        .run_until({
            let limiter = limiter.clone();
            async move {
                let held = limiter.slot().await;
                let waiter = {
                    let limiter = limiter.clone();
                    tokio::task::spawn_local(async move {
                        let _slot = limiter.slot().await;
                    })
                };
                tokio::task::yield_now().await;
                assert_eq!(limiter.waiting.get(), 1);
                waiter.abort();
                let _ = waiter.await;
                assert_eq!(limiter.waiting.get(), 0);
                drop(held);
            }
        })
        .await;
    assert_eq!((limiter.waiting.get(), limiter.in_flight.get()), (0, 0));
}

#[tokio::test]
async fn test_a_cancelled_request_never_keeps_a_slot() {
    let clock = Clock::new();
    let limiter = Rc::new(limiter_with_clock(1, &clock));
    let local = tokio::task::LocalSet::new();
    local
        .run_until({
            let limiter = limiter.clone();
            async move {
                let started = Rc::new(Cell::new(false));
                let holder = {
                    let limiter = limiter.clone();
                    let started = started.clone();
                    tokio::task::spawn_local(async move {
                        let _slot = limiter.slot().await;
                        started.set(true);
                        std::future::pending::<()>().await;
                    })
                };
                tokio::task::yield_now().await;
                assert!(started.get());
                assert_eq!(limiter.in_flight.get(), 1);
                holder.abort();
                let _ = holder.await;
                assert_eq!((limiter.in_flight.get(), limiter.waiting.get()), (0, 0));
                let _slot = tokio::time::timeout(Duration::from_millis(100), limiter.slot())
                    .await
                    .expect("a freed slot is given to the next request");
            }
        })
        .await;
    assert_eq!((limiter.in_flight.get(), limiter.waiting.get()), (0, 0));
}


#[tokio::test]
async fn test_a_woken_waiter_rechecks_retry_after() {
    let clock = Clock::new();
    let limiter = Rc::new(limiter_with_clock(2, &clock));
    let local = tokio::task::LocalSet::new();
    local
        .run_until({
            let limiter = limiter.clone();
            async move {
                let first = limiter.slot().await;
                let second = limiter.slot().await;
                let acquired = Rc::new(Cell::new(false));
                let waiter = {
                    let limiter = limiter.clone();
                    let acquired = acquired.clone();
                    tokio::task::spawn_local(async move {
                        let _slot = limiter.slot().await;
                        acquired.set(true);
                    })
                };
                tokio::task::yield_now().await;
                assert_eq!(limiter.waiting.get(), 1);
                drop(first);
                limiter.congested(Some(30.0));
                for _ in 0..5 {
                    tokio::task::yield_now().await;
                }
                assert!(!acquired.get());
                assert_eq!(limiter.in_flight.get(), 1);
                clock.t.set(31.0);
                drop(second);
                for _ in 0..5 {
                    tokio::task::yield_now().await;
                }
                assert!(acquired.get());
                waiter.await.unwrap();
            }
        })
        .await;
    assert_eq!((limiter.in_flight.get(), limiter.waiting.get()), (0, 0));
}

#[tokio::test]
async fn test_release_wakes_remaining_waiters_to_record_demand() {
    let clock = Clock::new();
    let limiter = Rc::new(limiter_with_clock(1, &clock));
    let local = tokio::task::LocalSet::new();
    local
        .run_until({
            let limiter = limiter.clone();
            async move {
                let held = limiter.slot().await;
                let started = Rc::new(Cell::new(0));
                let mut handles = Vec::new();
                for _ in 0..2 {
                    let limiter = limiter.clone();
                    let started = started.clone();
                    handles.push(tokio::task::spawn_local(async move {
                        let _slot = limiter.slot().await;
                        started.set(started.get() + 1);
                        std::future::pending::<()>().await;
                    }));
                }
                for _ in 0..3 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(limiter.waiting.get(), 2);
                limiter.short.set(false);
                drop(held);
                for _ in 0..5 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(started.get(), 1);
                assert!(limiter.short.get());
                assert_eq!((limiter.in_flight.get(), limiter.waiting.get()), (1, 1));
                for handle in handles {
                    handle.abort();
                    let _ = handle.await;
                }
            }
        })
        .await;
    assert_eq!((limiter.in_flight.get(), limiter.waiting.get()), (0, 0));
}

#[tokio::test]
async fn test_release_wakes_waiters_to_recalculate_the_retry_delay() {
    let limiter = Rc::new(SpeedLimiter::new(1));
    let local = tokio::task::LocalSet::new();
    local
        .run_until({
            let limiter = limiter.clone();
            async move {
                let held = limiter.slot().await;
                let acquired = Rc::new(Cell::new(false));
                let waiter = {
                    let limiter = limiter.clone();
                    let acquired = acquired.clone();
                    tokio::task::spawn_local(async move {
                        let _slot = limiter.slot().await;
                        acquired.set(true);
                    })
                };
                tokio::task::yield_now().await;
                assert_eq!(limiter.waiting.get(), 1);
                limiter.congested(Some(0.05));
                drop(held);
                tokio::time::timeout(Duration::from_secs(1), async {
                    while !acquired.get() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the waiter recalculates the delay instead of sleeping five seconds");
                waiter.await.unwrap();
            }
        })
        .await;
    assert_eq!((limiter.in_flight.get(), limiter.waiting.get()), (0, 0));
}

#[tokio::test]
async fn test_waiting_callers_are_served_in_order() {
    let clock = Clock::new();
    let limiter = Rc::new(limiter_with_clock(1, &clock));
    let order = Rc::new(RefCell::new(Vec::new()));
    let local = tokio::task::LocalSet::new();
    local
        .run_until({
            let limiter = limiter.clone();
            let order = order.clone();
            async move {
                let held = limiter.slot().await;
                let mut handles = Vec::new();
                for id in 1..=4 {
                    let limiter = limiter.clone();
                    let order = order.clone();
                    handles.push(tokio::task::spawn_local(async move {
                        let _slot = limiter.slot().await;
                        order.borrow_mut().push(id);
                        tokio::task::yield_now().await;
                    }));
                }
                for _ in 0..5 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(limiter.waiting.get(), 4);
                drop(held);
                for handle in handles {
                    handle.await.unwrap();
                }
            }
        })
        .await;
    assert_eq!(*order.borrow(), vec![1, 2, 3, 4]);
}

#[test]
fn test_grows_without_a_maximum_while_answers_stay_fast() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    assert_eq!(limiter.limit.get(), 8);
    let limits = serve(&limiter, &clock, |_| Some(100.0), 1000, 40);
    assert!(limits.into_iter().max().unwrap() > 200);
}

#[test]
fn test_settles_where_answers_begin_to_slow_down() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    let limits = serve(
        &limiter,
        &clock,
        |n| Some(100.0 * (1.0_f64).min(30.0 / n as f64)),
        1000,
        200,
    );
    assert!(
        limits[20..].iter().all(|n| (25..=45).contains(n)),
        "{limits:?}"
    );
}

#[test]
fn test_many_small_losses_do_not_add_up() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    let limits = serve(
        &limiter,
        &clock,
        |n| Some(100.0 * 0.99_f64.powi((n - 8) as i32)),
        1000,
        300,
    );
    assert!(limits.into_iter().max().unwrap() <= 40);
}

#[test]
fn test_gives_way_when_others_need_the_service() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    serve(&limiter, &clock, |_| Some(100.0), 1000, 40);
    assert!(limiter.limit.get() > 100);
    serve(
        &limiter,
        &clock,
        |n| Some(if n > 8 { 30.0 } else { 60.0 }),
        1000,
        40,
    );
    assert!(limiter.limit.get() < 14);
}

#[test]
fn test_does_not_grow_without_demand_or_without_a_comparison() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    assert!(
        serve(&limiter, &clock, |_| Some(100.0), 5, 40)
            .iter()
            .all(|n| *n == 8)
    );
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    assert!(
        serve(&limiter, &clock, |_| None, 1000, 40)
            .iter()
            .all(|n| *n == 8)
    );
}

#[test]
fn test_errors_halve_once_per_bad_moment_and_then_it_recovers() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    clock.t.set(100.0);
    for _ in 0..5 {
        limiter.congested(None);
    }
    assert_eq!(limiter.limit.get(), 4);
    for t in [200.0, 300.0, 400.0] {
        clock.t.set(t);
        limiter.congested(None);
    }
    assert_eq!(limiter.limit.get(), 1);
    limiter.answered(None, 1, 1.0);
    assert_eq!(limiter.limit.get(), 1);
    for t in [420.0, 440.0, 460.0] {
        clock.t.set(t);
        limiter.answered(None, 1, 1.0);
    }
    assert_eq!(limiter.limit.get(), 8);
}

#[test]
fn test_speed_of_an_answer() {
    assert_eq!(speed_of(2.0, 12.0, 500), Some(50.0));
    assert_eq!(speed_of(40.0, 50.0, 500), Some(10.0));
    assert_eq!(speed_of(2.0, 3.0, 5), None);
    assert_eq!(speed_of(3.0, 3.0, 500), None);
}

async fn take(limiter: &SpeedLimiter) -> bool {
    let _slot = limiter.slot().await;
    true
}

#[tokio::test]
async fn test_retry_after_blocks_new_requests() {
    let clock = Clock::new();
    let limiter = limiter_with_clock(8, &clock);
    limiter.congested(Some(30.0));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), take(&limiter))
            .await
            .is_err()
    );
    clock.t.set(31.0);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), take(&limiter))
            .await
            .unwrap()
    );
}

#[test]
fn test_provider_backoff_grows_and_unknown_resets_stay_unknown() {
    let folder = tempfile::tempdir().unwrap();
    let db = Rc::new(Database::open(&folder.path().join("council.db")).unwrap());
    let p = Providers::new(db);
    assert!(p.status("x").unwrap().available());
    let first = p
        .failed("x", Outcome::Unavailable, "HTTP 503", None)
        .unwrap();
    let second = p
        .failed("x", Outcome::Unavailable, "HTTP 503", None)
        .unwrap();
    assert!(!second.available());
    assert!(!second.reset_known);
    assert!(second.down_until - now() > 1.5 * (first.down_until - now()));
    let known = p
        .failed("x", Outcome::Quota, "limit", Some(now() + 500.0))
        .unwrap();
    assert!(known.reset_known);
    assert_eq!((known.down_until - now()).round(), 500.0);
    p.succeeded("x").unwrap();
    assert!(p.status("x").unwrap().available());
    p.pause("x", true, None).unwrap();
    p.succeeded("x").unwrap();
    assert!(!p.status("x").unwrap().available());
}
