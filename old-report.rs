use std::time::Duration;
#[derive(Clone,Copy,Ord,PartialOrd,Eq,PartialEq)]
struct Time(u64);
impl std::ops::Sub for Time{type Output=Duration;fn sub(self,r:Self)->Duration{Duration::from_nanos(self.0-r.0)}}
impl std::ops::Add<Duration> for Time{type Output=Self;fn add(self,r:Duration)->Self{Time(self.0+r.as_nanos() as u64)}}
type Outcome=Result<(),String>;
struct Tracked(Vec<Time>);
impl Tracked{fn presented(&self,_:&str,_:bool)->Vec<Time>{self.0.clone()}}
struct Probe{refresh:Duration,requested:Option<Time>,windows:[Tracked;2],serials:bool,elapsed:[Duration;2],start:Time}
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
    fn matches_refresh(gap: Duration, refresh: Duration) -> bool {
        gap.abs_diff(refresh) <= refresh / 100
    }

    fn measure(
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


impl Probe {        fn report(&mut self) -> Outcome {
            let refresh = self.refresh;
            let requested = self.requested.ok_or("missing open request")?;
            let primary = self.windows[0].presented("primary", self.serials);
            let peer = self.windows[1].presented("secondary", self.serials);
            let first = peer.first().map(|&at| at - requested);
            println!(
                "open first={:.3?} second={:.3?} refresh={refresh:.3?}",
                self.elapsed[0], self.elapsed[1]
            );
            println!(
                "wait_before_open={:.3?} request_to_secondary={first:.3?}",
                self.start - requested
            );
            // include time spent waiting for a frame as well as the open.
            let until = self.start + self.elapsed[1] + refresh * 8;
            let max = measure(&primary, requested, until, refresh)?;
            println!("primary_max_gap={max:.3?}");
            first.ok_or("no confirmed secondary presentation")?;
            if self.elapsed[1] >= refresh || max > refresh + refresh / 2 {
                return Err("missed the budget on this display".into());
            }
            Ok(())
        }
}
fn main(){
 let refresh=Duration::from_nanos(16_666_667);
 let requested=Time(1_000_000_000);
 let horizon=requested+refresh*12;
 let peer=Time(1_490_000_000);
 let mut p=Probe{refresh,requested:Some(requested),windows:[Tracked((0..73).map(|i|Time(i*16_666_667)).collect()),Tracked(vec![peer])],serials:false,elapsed:[Duration::ZERO,Duration::from_millis(1)],start:Time(1_005_000_000)};
 let r=p.report();
 println!("exact_report={r:?}; late_by={:?} against declared synthetic comparison horizon",peer-horizon);
 assert_eq!(r,Ok(()),"control: old report accepts this synthetic schedule");
 assert!(peer<horizon || r.is_err(),"diagnostic comparison would misclassify a receipt after the declared horizon");
}
