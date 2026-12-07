//! One-line health verdict for the Overview strip: a message key + string params only (no text).
//! Port of `serverHealth.ts`.
use crate::js_compat::js_num_str;
use crate::json_util::js_round;
use crate::server_metrics::{Rates, Sample, SlowOp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    pub tone: Tone,
    pub key: &'static str,
    /// Message parameters in a fixed order (name, value).
    pub params: Vec<(&'static str, String)>,
}

pub struct HealthInput<'a> {
    pub rates: Option<&'a Rates>,
    pub sample: Option<&'a Sample>,
    pub slow_ops: &'a [SlowOp],
    pub threshold_secs: f64,
    pub permitted: bool,
    pub stale: bool,
    pub retry_in_secs: f64,
}

const CONN_HIGH_PCT: f64 = 80.0;

/// Priority: lost > not permitted > slow ops > connections ≥ 80 % > stable.
pub fn health_summary(i: &HealthInput) -> Health {
    let h = |tone, key, params| Health { tone, key, params };
    if i.stale {
        return h(Tone::Error, "health_lost", vec![("secs", js_num_str(i.retry_in_secs))]);
    }
    if !i.permitted {
        return h(Tone::Warn, "health_not_permitted", vec![]);
    }
    let slow = i.slow_ops.iter().filter(|o| o.secs >= i.threshold_secs).count();
    if slow > 0 {
        return h(Tone::Warn, "health_slow_ops", vec![("count", slow.to_string()), ("secs", js_num_str(i.threshold_secs))]);
    }
    if let Some(s) = i.sample {
        let total = s.conn_current + s.conn_available;
        let pct = if total > 0.0 { js_round(s.conn_current / total * 100.0) } else { 0.0 };
        if pct >= CONN_HIGH_PCT {
            return h(Tone::Warn, "health_conn_high", vec![("pct", js_num_str(pct))]);
        }
    }
    h(
        Tone::Ok,
        "health_stable",
        vec![
            ("ops", i.rates.map_or_else(|| "—".into(), |r| js_num_str(js_round(r.ops)))),
            ("conns", i.sample.map_or_else(|| "—".into(), |s| js_num_str(s.conn_current))),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_metrics::{OpCounts, OpId, OpKind};

    fn sample(cur: f64, avail: f64) -> Sample {
        Sample {
            at: 0.0,
            uptime: 10.0,
            opcounters: OpCounts::default(),
            conn_current: cur,
            conn_available: avail,
            net_in: 0.0,
            net_out: 0.0,
            mem_resident_mb: None,
            host: None,
            version: None,
        }
    }
    fn rates() -> Rates {
        let mut by_kind = OpCounts::default();
        by_kind.set(OpKind::Query, 1240.4);
        Rates { ops: 1240.4, by_kind, net_in_per_sec: 0.0, net_out_per_sec: 0.0 }
    }
    fn op(secs: f64) -> SlowOp {
        SlowOp { opid: OpId::Num(secs), op: "query".into(), ns: "a.b".into(), secs, client: String::new(), app_name: String::new() }
    }
    fn p(k: &'static str, v: &str) -> (&'static str, String) {
        (k, v.to_string())
    }

    struct Base {
        rates: Option<Rates>,
        sample: Option<Sample>,
        slow: Vec<SlowOp>,
        threshold: f64,
        permitted: bool,
        stale: bool,
        retry: f64,
    }
    fn base() -> Base {
        Base { rates: Some(rates()), sample: Some(sample(38.0, 800.0)), slow: vec![], threshold: 1.0, permitted: true, stale: false, retry: 0.0 }
    }
    fn run(b: &Base) -> Health {
        health_summary(&HealthInput {
            rates: b.rates.as_ref(),
            sample: b.sample.as_ref(),
            slow_ops: &b.slow,
            threshold_secs: b.threshold,
            permitted: b.permitted,
            stale: b.stale,
            retry_in_secs: b.retry,
        })
    }

    #[test]
    fn stale_beats_everything() {
        let b = Base { stale: true, permitted: false, slow: vec![op(9.0)], retry: 4.0, ..base() };
        assert_eq!(run(&b), Health { tone: Tone::Error, key: "health_lost", params: vec![p("secs", "4")] });
    }

    #[test]
    fn not_permitted_beats_slow_ops() {
        let b = Base { permitted: false, slow: vec![op(9.0)], ..base() };
        assert_eq!(run(&b), Health { tone: Tone::Warn, key: "health_not_permitted", params: vec![] });
    }

    #[test]
    fn slow_ops_count_at_threshold() {
        let b = Base { slow: vec![op(30.0), op(6.0), op(5.0)], threshold: 5.0, sample: Some(sample(85.0, 15.0)), ..base() };
        assert_eq!(run(&b), Health { tone: Tone::Warn, key: "health_slow_ops", params: vec![p("count", "3"), p("secs", "5")] });
    }

    #[test]
    fn slow_ops_below_threshold_ignored() {
        assert_eq!(run(&Base { slow: vec![op(2.0)], threshold: 5.0, ..base() }).key, "health_stable");
    }

    #[test]
    fn connections_high() {
        assert_eq!(
            run(&Base { sample: Some(sample(85.0, 15.0)), ..base() }),
            Health { tone: Tone::Warn, key: "health_conn_high", params: vec![p("pct", "85")] }
        );
        assert_eq!(run(&Base { sample: Some(sample(79.0, 21.0)), ..base() }).key, "health_stable");
    }

    #[test]
    fn stable_with_ops_and_conns() {
        assert_eq!(run(&base()), Health { tone: Tone::Ok, key: "health_stable", params: vec![p("ops", "1240"), p("conns", "38")] });
    }

    #[test]
    fn stable_without_data_uses_dash() {
        assert_eq!(
            run(&Base { rates: None, sample: None, ..base() }),
            Health { tone: Tone::Ok, key: "health_stable", params: vec![p("ops", "—"), p("conns", "—")] }
        );
    }
}
