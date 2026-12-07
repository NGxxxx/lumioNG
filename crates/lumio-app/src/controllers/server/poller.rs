//! Live samples of the Host Overview dashboard (port of `overviewPoller.svelte.ts`), without I/O:
//! the host controller asks `due()`, runs the requests, and hands the replies to `finish()`.
//! Polls only between `start()` and `stop()` (Overview shown), never has two ticks in flight, and
//! stretches the interval when the server is slow. A pause, a hidden period or a server restart
//! shows as a break in every sparkline, never as a rate averaged across the gap.

use std::time::{Duration, Instant};

use lumio_domain::server_health::{health_summary, Health, HealthInput};
use lumio_domain::server_metrics::{next_delay, parse_sample, parse_slow_ops, push_point, rates, Point, ProfileEntry, Rates, Sample, SlowOp, SERIES_CAP};

pub const INTERVALS: [u64; 3] = [2000, 5000, 10000];
pub const PROFILER_EVERY: Duration = Duration::from_secs(30);
pub const PROFILER_PER_DB: i64 = 20;
pub const PROFILER_SHOWN: usize = 50;
/// prefs.json key of the remembered interval per saved connection (same key and shape as 0.6.0:
/// `{ "<connId>": 2000 | 5000 | 10000 | null }`).
pub const INTERVAL_PREF_KEY: &str = "lumio.overviewInterval.v1";

/// Series index: ops/s, connections, network bytes/s, resident memory.
pub const OPS: usize = 0;
pub const CONNS: usize = 1;
pub const NET: usize = 2;
pub const MEM: usize = 3;

/// The profiler section: `None` = unreadable (not shown); `enabled` = some database records.
#[derive(Debug, Clone, PartialEq)]
pub struct Profiler {
    pub enabled: bool,
    pub entries: Vec<ProfileEntry>,
}

pub struct Poller {
    /// ms; `None` = paused.
    pub interval: Option<u64>,
    pub threshold: u32,
    prev: Option<Sample>,
    pub latest: Option<Sample>,
    pub rates: Option<Rates>,
    pub series: [Vec<Point>; 4],
    pub slow: Vec<SlowOp>,
    pub profiler: Option<Profiler>,
    pub permitted: bool,
    pub stale: bool,
    pub retry_in_secs: f64,
    running: bool,
    gen: u64,
    in_flight: bool,
    next_at: Option<Instant>,
    gap_pending: bool,
    profiler_at: Option<Instant>,
    profiler_busy: bool,
}

/// The remembered interval of saved connection `conn_id` in the prefs value `saved`: `Some(None)` =
/// paused, `None` = nothing (valid) remembered.
pub fn remembered_interval(saved: Option<&str>, conn_id: Option<u32>) -> Option<Option<u64>> {
    let map: serde_json::Value = serde_json::from_str(saved?).ok()?;
    let v = map.as_object()?.get(&conn_id?.to_string())?;
    match v {
        serde_json::Value::Null => Some(None),
        v => v.as_u64().filter(|ms| INTERVALS.contains(ms)).map(Some),
    }
}

/// The prefs value after remembering `ms` for `conn_id` (other connections kept).
pub fn with_interval(saved: Option<&str>, conn_id: u32, ms: Option<u64>) -> String {
    let mut map = saved
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    map.insert(conn_id.to_string(), ms.map_or(serde_json::Value::Null, serde_json::Value::from));
    serde_json::Value::Object(map).to_string()
}

impl Poller {
    /// `interval`: the remembered choice, else 5 s on PROD and 2 s elsewhere.
    pub fn new(remembered: Option<Option<u64>>, prod: bool) -> Poller {
        Poller {
            interval: remembered.unwrap_or(Some(if prod { 5000 } else { 2000 })),
            threshold: 1,
            prev: None,
            latest: None,
            rates: None,
            series: Default::default(),
            slow: Vec::new(),
            profiler: None,
            permitted: true,
            stale: false,
            retry_in_secs: 0.0,
            running: false,
            gen: 0,
            in_flight: false,
            next_at: None,
            gap_pending: false,
            profiler_at: None,
            profiler_busy: false,
        }
    }

    pub fn running(&self) -> bool {
        self.running
    }

    pub fn start(&mut self, now: Instant) {
        if self.running {
            return;
        }
        self.running = true;
        if self.prev.is_some() {
            self.gap_pending = true;
        }
        self.restart(now);
    }

    pub fn stop(&mut self) {
        self.running = false;
        self.gen += 1; // an in-flight tick is dropped and schedules nothing
        self.next_at = None;
    }

    fn restart(&mut self, now: Instant) {
        self.gen += 1;
        self.next_at = (self.running && self.interval.is_some()).then_some(now);
    }

    pub fn set_interval(&mut self, ms: Option<u64>, now: Instant) {
        if ms == self.interval {
            return;
        }
        if self.interval.is_none() && self.prev.is_some() {
            self.gap_pending = true; // resuming from Paused
        }
        self.interval = ms;
        self.restart(now);
    }

    pub fn set_threshold(&mut self, t: u32) {
        self.threshold = t;
        self.slow.retain(|o| o.secs >= t as f64);
    }

    /// A tick should start now.
    pub fn due(&self, now: Instant) -> bool {
        self.running && self.interval.is_some() && !self.in_flight && self.next_at.is_some_and(|at| at <= now)
    }

    /// Marks a tick as started; returns its generation (pass it to `finish`).
    pub fn begin(&mut self) -> u64 {
        self.in_flight = true;
        self.gen
    }

    /// The profiler should be re-read (every 30 s while polling).
    pub fn profiler_due(&mut self, now: Instant) -> bool {
        if self.profiler_busy || self.profiler_at.is_some_and(|at| now.duration_since(at) < PROFILER_EVERY) {
            return false;
        }
        self.profiler_busy = true;
        self.profiler_at = Some(now);
        true
    }

    pub fn profiler_done(&mut self, gen: u64, profiler: Option<Profiler>) {
        self.profiler_busy = false;
        if gen == self.gen {
            self.profiler = profiler;
        }
    }

    /// The tick of generation `gen` answered. `metrics`: the `server_metrics` text and its arrival
    /// time (epoch ms), or whether the error was a permission error; `slow`: the `slow_ops` texts.
    pub fn finish(&mut self, gen: u64, metrics: Result<(String, f64), bool>, slow: Option<Vec<String>>, took_ms: f64, now: Instant) {
        self.in_flight = false;
        if gen != self.gen {
            // Stopped, paused or restarted meanwhile: drop the late result (start right away if a
            // restart was waiting for this tick).
            return;
        }
        match metrics {
            Ok((text, at)) => {
                if let Some(s) = parse_sample(&text, at) {
                    self.record(s);
                }
                self.permitted = true;
                self.stale = false;
            }
            Err(true) => {
                self.permitted = false;
                self.stale = false;
            }
            Err(false) => self.stale = true,
        }
        if let Some(texts) = slow {
            self.slow = parse_slow_ops(&texts, lumio_domain::host::OWN_APP_NAME);
            self.slow.retain(|o| o.secs >= self.threshold as f64);
        }
        match self.interval {
            Some(ms) if self.running => {
                let delay = next_delay(ms as f64, took_ms).max(0.0);
                self.retry_in_secs = (delay / 1000.0).round().max(1.0);
                self.next_at = Some(now + Duration::from_millis(delay as u64));
            }
            _ => self.next_at = None,
        }
    }

    fn record(&mut self, sample: Sample) {
        let resumed = self.gap_pending && self.prev.is_some();
        self.gap_pending = false;
        let r = match &self.prev {
            Some(p) if !resumed => rates(p, &sample),
            _ => None,
        };
        let broken = resumed || (self.prev.is_some() && r.is_none());
        let at = sample.at;
        let push = |s: &mut Vec<Point>, p: Point| *s = push_point(s, p, SERIES_CAP);
        if broken {
            for s in self.series.iter_mut() {
                push(s, None);
            }
        }
        if let Some(r) = &r {
            push(&mut self.series[OPS], Some((at, r.ops)));
            push(&mut self.series[NET], Some((at, r.net_in_per_sec + r.net_out_per_sec)));
        }
        push(&mut self.series[CONNS], Some((at, sample.conn_current)));
        if let Some(mb) = sample.mem_resident_mb {
            push(&mut self.series[MEM], Some((at, mb)));
        }
        self.prev = Some(sample.clone());
        self.latest = Some(sample);
        self.rates = r;
    }

    /// A slow op was killed: drop it from the list.
    pub fn forget_slow(&mut self, opid: &lumio_domain::server_metrics::OpId) {
        self.slow.retain(|o| &o.opid != opid);
    }

    pub fn health(&self) -> Health {
        health_summary(&HealthInput {
            rates: self.rates.as_ref(),
            sample: self.latest.as_ref(),
            slow_ops: &self.slow,
            threshold_secs: self.threshold as f64,
            permitted: self.permitted,
            stale: self.stale,
            retry_in_secs: self.retry_in_secs,
        })
    }
}

/// SVG path (viewbox 100 × 100) of a sparkline; a `None` point breaks the line. "" with < 2 points.
pub fn sparkline_path(points: &[Point]) -> String {
    let values: Vec<f64> = points.iter().flatten().map(|(_, v)| *v).collect();
    if values.len() < 2 {
        return String::new();
    }
    let (min, max) = values.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| (a.min(*v), b.max(*v)));
    let span = if max > min { max - min } else { 1.0 };
    let step = 100.0 / (SERIES_CAP.max(2) - 1) as f64;
    // Right-aligned: the newest point is at the right edge.
    let offset = SERIES_CAP.saturating_sub(points.len()) as f64 * step;
    let mut out = String::new();
    let mut pen_down = false;
    for (i, p) in points.iter().enumerate() {
        match p {
            Some((_, v)) => {
                let x = offset + i as f64 * step;
                let y = if max > min { 95.0 - (v - min) / span * 90.0 } else { 50.0 };
                out.push_str(&format!("{}{x:.1} {y:.1} ", if pen_down { "L " } else { "M " }));
                pen_down = true;
            }
            None => pen_down = false,
        }
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(uptime: f64, query: f64, conns: f64) -> String {
        format!(
            r#"{{"host":"h","version":"8.0.4","uptime":{uptime},"opcounters":{{"insert":0,"query":{query},"update":0,"delete":0,"getmore":0,"command":0}},"connections":{{"current":{conns},"available":100}},"network":{{"bytesIn":0,"bytesOut":0}},"mem":{{"resident":64}}}}"#
        )
    }

    fn tick(p: &mut Poller, now: Instant, t: String, at: f64) {
        assert!(p.due(now), "a tick is due");
        let g = p.begin();
        p.finish(g, Ok((t, at)), Some(vec![]), 10.0, now);
    }

    #[test]
    fn rates_need_two_samples_and_gaps_break_every_series() {
        let now = Instant::now();
        let mut p = Poller::new(None, false);
        assert_eq!(p.interval, Some(2000));
        p.start(now);
        tick(&mut p, now, text(10.0, 0.0, 5.0), 0.0);
        assert!(p.rates.is_none());
        assert_eq!(p.series[CONNS].len(), 1);
        let later = now + Duration::from_secs(2);
        tick(&mut p, later, text(12.0, 20.0, 6.0), 2000.0);
        assert_eq!(p.rates.as_ref().unwrap().ops, 10.0);
        assert_eq!(p.series[OPS], vec![Some((2000.0, 10.0))]);

        // Hidden then shown again: a break, no rate across the gap.
        p.stop();
        p.start(later);
        tick(&mut p, later, text(30.0, 100.0, 6.0), 20_000.0);
        assert!(p.rates.is_none());
        assert_eq!(p.series[OPS].last(), Some(&None));
        assert_eq!(p.series[CONNS].iter().filter(|x| x.is_none()).count(), 1);
    }

    #[test]
    fn never_two_ticks_and_late_results_are_dropped() {
        let now = Instant::now();
        let mut p = Poller::new(None, false);
        p.start(now);
        let g = p.begin();
        assert!(!p.due(now), "one tick in flight");
        p.set_interval(Some(5000), now); // restart while in flight
        p.finish(g, Ok((text(1.0, 0.0, 1.0), 0.0)), None, 1.0, now);
        assert!(p.latest.is_none(), "the late result of the old generation is dropped");
        assert!(p.due(now), "the restart runs once the old tick settled");
    }

    #[test]
    fn pause_stops_scheduling_and_errors_mark_stale_or_denied() {
        let now = Instant::now();
        let mut p = Poller::new(Some(None), false);
        p.start(now);
        assert!(!p.due(now), "paused");
        p.set_interval(Some(2000), now);
        let g = p.begin();
        p.finish(g, Err(true), None, 1.0, now);
        assert!(!p.permitted && !p.stale);
        assert_eq!(p.health().key, "health_not_permitted");
        assert!(!p.due(now) && p.due(now + Duration::from_secs(2)));
        let g = p.begin();
        p.finish(g, Err(false), None, 3000.0, now);
        assert!(p.stale);
        assert_eq!(p.retry_in_secs, 5.0, "a slow server stretches the interval (1.5 × 3 s)");
        assert_eq!(p.health().key, "health_lost");
    }

    #[test]
    fn threshold_filters_slow_ops() {
        let now = Instant::now();
        let mut p = Poller::new(None, true);
        assert_eq!(p.interval, Some(5000), "PROD polls every 5 s by default");
        p.start(now);
        let g = p.begin();
        let ops = vec![r#"{"opid":1,"op":"query","ns":"a.b","secs_running":7}"#.to_string(), r#"{"opid":2,"op":"query","ns":"a.b","secs_running":2}"#.into()];
        p.finish(g, Ok((text(1.0, 0.0, 1.0), 0.0)), Some(ops), 1.0, now);
        assert_eq!(p.slow.len(), 2);
        assert_eq!(p.health().key, "health_slow_ops");
        p.set_threshold(5);
        assert_eq!(p.slow.len(), 1);
    }

    #[test]
    fn intervals_are_remembered_per_saved_connection() {
        assert_eq!(remembered_interval(None, Some(1)), None);
        let v = with_interval(None, 3, Some(5000));
        assert_eq!(remembered_interval(Some(&v), Some(3)), Some(Some(5000)));
        let v = with_interval(Some(&v), 4, None);
        assert_eq!(remembered_interval(Some(&v), Some(4)), Some(None));
        assert_eq!(remembered_interval(Some(&v), Some(3)), Some(Some(5000)), "others kept");
        assert_eq!(remembered_interval(Some(r#"{"3":1234}"#), Some(3)), None, "unknown values ignored");
        assert_eq!(remembered_interval(Some(&v), None), None, "ad-hoc sessions remember nothing");
    }

    #[test]
    fn sparkline_paths_break_on_gaps() {
        assert_eq!(sparkline_path(&[Some((0.0, 1.0))]), "");
        let p = sparkline_path(&[Some((0.0, 1.0)), Some((1.0, 2.0)), None, Some((3.0, 2.0)), Some((4.0, 1.0))]);
        assert_eq!(p.matches('M').count(), 2, "{p}");
        assert!(p.ends_with("95.0"), "lowest value at the bottom: {p}");
    }
}
