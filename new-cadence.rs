
use std::time::Duration;
#[derive(Clone,Copy,Ord,PartialOrd,Eq,PartialEq,Debug)]
struct Time(u64);
impl Time { fn from_nanos(n:u64)->Self{Self(n)} }
impl std::ops::Sub for Time{type Output=Duration;fn sub(self,r:Self)->Duration{Duration::from_nanos(self.0-r.0)}}
impl std::ops::Add<Duration> for Time{type Output=Self;fn add(self,r:Duration)->Self{Time(self.0+r.as_nanos() as u64)}}
#[cfg(any(target_os = "macos", test))]
mod cadence {
    use std::time::Duration;

    use crate::Time;

    // Every mode observes the same request-relative window. A later
    // drain can collect feedback but cannot extend this measurement.
    pub(super) const OBSERVATION_REFRESHES: u32 = 12;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Secondary {
        NotRequested,
        OpenNotStarted,
        InWindow(Duration),
        Late(Duration),
        Missing,
    }

    pub(super) fn observation_end(requested: Time, refresh: Duration) -> Time {
        requested + refresh * OBSERVATION_REFRESHES
    }

    pub(super) fn secondary(first: Option<Time>, requested: Time, until: Time) -> Secondary {
        match first {
            Some(at) if (requested..until).contains(&at) => Secondary::InWindow(at - requested),
            Some(at) if at >= until => Secondary::Late(at - requested),
            _ => Secondary::Missing,
        }
    }

    pub(super) fn verdict(
        open_time: Duration,
        max_gap: Duration,
        refresh: Duration,
        secondary: Secondary,
    ) -> Result<(), &'static str> {
        if open_time >= refresh || max_gap > refresh + refresh / 2 {
            return Err("missed the budget on this display");
        }
        match secondary {
            Secondary::NotRequested | Secondary::InWindow(_) => Ok(()),
            Secondary::OpenNotStarted => Err("inconclusive: no open within observation window"),
            Secondary::Late(_) => {
                Err("inconclusive: first secondary presentation after observation")
            }
            Secondary::Missing => Err("inconclusive: no confirmed secondary presentation"),
        }
    }

    // include both intervals that cross the measurement boundaries.
    // without a presentation on either side the result is inconclusive.
    fn max_gap(times: &[Time], start: Time, until: Time) -> Option<Duration> {
        let begin = times.partition_point(|&at| at < start).checked_sub(1)?;
        let end = times.partition_point(|&at| at < until);
        times
            .get(begin..=end)?
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .max()
    }

    // allow 1% timestamp jitter on a fixed-rate display.
    pub(super) fn matches_refresh(gap: Duration, refresh: Duration) -> bool {
        gap.abs_diff(refresh) <= refresh / 100
    }

    pub(super) fn measure(
        times: &[Time],
        requested: Time,
        until: Time,
        refresh: Duration,
    ) -> Result<Duration, &'static str> {
        if refresh.is_zero() {
            return Err("no initial display ticks");
        }
        let before = times.partition_point(|&at| at < requested);
        let baseline = times[..before]
            .last_chunk::<9>()
            .ok_or("need eight primary intervals before the open request")?;
        if !baseline
            .windows(2)
            .all(|pair| matches_refresh(pair[1] - pair[0], refresh))
        {
            return Err("primary cadence already unstable before the open request");
        }
        max_gap(times, requested, until).ok_or("missing primary presentations around the open")
    }

    #[test]
    fn drain_receipts_do_not_extend_the_observation_window() {
        let t = Time::from_nanos;
        let refresh = Duration::from_nanos(100);
        let requested = t(900);
        let until = observation_end(requested, refresh);
        assert_eq!(until, t(2100));
        let frames: [_; 23] = std::array::from_fn(|i| t(i as u64 * 100));
        assert_eq!(measure(&frames, requested, until, refresh), Ok(refresh));
        assert!(measure(&frames[..21], requested, until, refresh).is_err());
        assert_eq!(
            secondary(Some(t(2099)), requested, until),
            Secondary::InWindow(Duration::from_nanos(1199))
        );
        assert_eq!(
            secondary(Some(t(2100)), requested, until),
            Secondary::Late(Duration::from_nanos(1200))
        );
        assert_eq!(secondary(None, requested, until), Secondary::Missing);
    }

    #[test]
    fn the_report_requires_comparable_receipts_and_preserves_cadence_budgets() {
        let ms = Duration::from_millis;
        let refresh = ms(16);
        let classify = |open, gap, secondary| verdict(open, gap, refresh, secondary);
        let in_window = Secondary::InWindow(ms(50));
        assert_eq!(classify(ms(1), refresh, in_window), Ok(()));
        assert_eq!(
            classify(Duration::ZERO, refresh, Secondary::NotRequested),
            Ok(())
        );
        assert!(
            classify(ms(1), refresh, Secondary::Late(ms(490)))
                .unwrap_err()
                .contains("after observation")
        );
        assert!(
            classify(ms(1), refresh, Secondary::Missing)
                .unwrap_err()
                .contains("no confirmed")
        );
        assert!(
            classify(Duration::ZERO, refresh, Secondary::OpenNotStarted)
                .unwrap_err()
                .contains("no open")
        );
        assert!(
            classify(refresh, refresh, in_window)
                .unwrap_err()
                .contains("missed the budget")
        );
        assert_eq!(classify(ms(1), ms(24), in_window), Ok(()));
        assert!(
            classify(Duration::ZERO, ms(25), Secondary::NotRequested)
                .unwrap_err()
                .contains("missed the budget")
        );
    }

    #[test]
    fn require_a_steady_primary_before_the_request() {
        let t = Time::from_nanos;
        let mut frames: [_; 12] = std::array::from_fn(|i| t(i as u64 * 100));
        let refresh = Duration::from_nanos(100);
        let check = |times: &[Time]| measure(times, t(900), t(1100), refresh);
        assert_eq!(check(&frames), Ok(refresh));
        assert!(check(&frames[1..]).is_err());
        frames[9] = t(951);
        assert_eq!(check(&frames), Ok(Duration::from_nanos(151)));
        frames[9] = t(900);
        frames[4] = t(401);
        assert_eq!(check(&frames), Ok(refresh));
        frames[4] = t(402);
        assert!(check(&frames).is_err());
        assert!(measure(&frames, t(900), t(1100), Duration::ZERO).is_err());
    }

    #[test]
    fn measure_across_the_call_and_through_first_paint() {
        let t = Time::from_nanos;
        let times = [0, 1, 4, 5, 9, 11].map(t);
        let measure = |times| max_gap(times, t(2), t(8));
        assert_eq!(measure(&times), Some(Duration::from_nanos(4)));
        assert_eq!(measure(&times[2..]), None);
        assert_eq!(measure(&times[..4]), None);
        assert_eq!(max_gap(&times, t(2), t(4)), Some(Duration::from_nanos(3)));
    }
}

