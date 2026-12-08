//! Per-IP sliding-window rate limiting for login attempts, plus a failure
//! lockout. Only logins are limited; authenticated routing is not.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Attempts allowed per window.
const WINDOW: Duration = Duration::from_secs(60);
const MAX_ATTEMPTS: usize = 5;
/// Consecutive failures before lockout.
const FAILURES_BEFORE_LOCKOUT: u32 = 8;
const LOCKOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Default)]
struct IpState {
    attempts: Vec<Instant>,
    consecutive_failures: u32,
    locked_until: Option<Instant>,
}

#[derive(Debug, Default)]
pub struct LoginRateLimiter {
    states: HashMap<IpAddr, IpState>,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// Allowed to proceed.
    Allow,
    /// Too many attempts in the window.
    RateLimited { retry_after_secs: u64 },
    /// Locked out after repeated failures.
    LockedOut { retry_after_secs: u64 },
}

impl LoginRateLimiter {
    /// Record a login *attempt* (before credential checks).
    pub fn check(&mut self, ip: IpAddr, now: Instant) -> Verdict {
        let state = self.states.entry(ip).or_default();
        if let Some(until) = state.locked_until {
            if now < until {
                return Verdict::LockedOut {
                    retry_after_secs: (until - now).as_secs(),
                };
            }
            state.locked_until = None;
        }
        state.attempts.retain(|t| now.duration_since(*t) < WINDOW);
        if state.attempts.len() >= MAX_ATTEMPTS {
            let oldest = state.attempts[0];
            let retry = WINDOW.saturating_sub(now.duration_since(oldest));
            return Verdict::RateLimited {
                retry_after_secs: retry.as_secs().max(1),
            };
        }
        state.attempts.push(now);
        Verdict::Allow
    }

    /// Record a successful login: resets the failure streak.
    pub fn record_success(&mut self, ip: IpAddr) {
        if let Some(state) = self.states.get_mut(&ip) {
            state.consecutive_failures = 0;
        }
    }

    /// Record a failed login; trips the lockout past the threshold.
    pub fn record_failure(&mut self, ip: IpAddr, now: Instant) {
        let state = self.states.entry(ip).or_default();
        state.consecutive_failures += 1;
        if state.consecutive_failures >= FAILURES_BEFORE_LOCKOUT {
            state.locked_until = Some(now + LOCKOUT);
            state.consecutive_failures = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window_kicks_in() {
        let mut rl = LoginRateLimiter::default();
        let ip = "1.2.3.4".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..MAX_ATTEMPTS {
            assert_eq!(rl.check(ip, t0), Verdict::Allow, "attempt {i}");
        }
        assert_eq!(
            rl.check(ip, t0),
            Verdict::RateLimited {
                retry_after_secs: 60
            }
        );
        // window slides: after 61s the slot frees up
        let t1 = t0 + Duration::from_secs(61);
        assert_eq!(rl.check(ip, t1), Verdict::Allow);
    }

    #[test]
    fn lockout_after_repeated_failures() {
        let mut rl = LoginRateLimiter::default();
        let ip = "9.9.9.9".parse().unwrap();
        let t0 = Instant::now();
        for i in 0..FAILURES_BEFORE_LOCKOUT {
            // keep the window from tripping first
            let _ = rl.check(ip, t0 + Duration::from_secs(i as u64 * 10));
            rl.record_failure(ip, t0 + Duration::from_secs(i as u64 * 10));
        }
        let verdict = rl.check(ip, t0 + Duration::from_secs(80));
        assert!(matches!(verdict, Verdict::LockedOut { .. }));
    }

    #[test]
    fn success_resets_failures() {
        let mut rl = LoginRateLimiter::default();
        let ip = "::1".parse().unwrap();
        let t0 = Instant::now();
        // Half a lockout-threshold of failures...
        for _ in 0..FAILURES_BEFORE_LOCKOUT / 2 {
            rl.record_failure(ip, t0);
        }
        // ...a success (resets the streak)... then the same amount again.
        rl.record_success(ip);
        for _ in 0..FAILURES_BEFORE_LOCKOUT / 2 {
            rl.record_failure(ip, t0);
        }
        // Without the reset the streak (7) would be under the threshold too,
        // so also verify the converse: 4+4 with no success WOULD lock out.
        let mut rl2 = LoginRateLimiter::default();
        for _ in 0..FAILURES_BEFORE_LOCKOUT {
            rl2.record_failure(ip, t0);
        }
        assert!(matches!(
            rl2.check(ip, t0 + Duration::from_secs(61)),
            Verdict::LockedOut { .. }
        ));
        // And our reset streak does not lock out once the window slides.
        assert_eq!(rl.check(ip, t0 + Duration::from_secs(61)), Verdict::Allow);
    }
}
