//! Debug-only `LUMIO_DEV_PROBE` frame-cost probe: `;`-separated steps that feed the window its own
//! events (`dispatch_event`, never desktop input) and report per-frame render time and main-thread
//! CPU on stderr. Steps: `wait:<ms>`, `accept` (workspace restore), `close` (session manager),
//! `shot:<path>` (PPM), `vscroll|hscroll:<label>:<x>:<y>:<px>:<n>` (n wheel events, half one way,
//! half back), `hover:<label>:<x>:<y0>:<y1>:<n>`, `redraw:<label>:<n>` (repaints, nothing changed),
//! `quit`. Events are 16 ms apart.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, RenderingState};

use crate::AppWindow;

#[derive(Default)]
struct Probe {
    active: bool,
    renders: Vec<f64>,
    events: Vec<f64>,
    /// When each frame ended, from the window start (ms).
    ends: Vec<f64>,
    t0: Option<Instant>,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
    static FRAME_T0: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn thread_cpu_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat").ok().and_then(|s| s.split_whitespace().next()?.parse().ok()).unwrap_or(0)
}

pub fn install(ui: &AppWindow) {
    let Ok(spec) = std::env::var("LUMIO_DEV_PROBE") else { return };
    let steps: VecDeque<String> = spec.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
    let r = ui.window().set_rendering_notifier(|state, _| match state {
        RenderingState::BeforeRendering => FRAME_T0.with(|t| t.set(Some(Instant::now()))),
        RenderingState::AfterRendering => {
            if let Some(t0) = FRAME_T0.with(|t| t.take()) {
                PROBE.with(|p| {
                    let mut p = p.borrow_mut();
                    if p.active {
                        p.renders.push(t0.elapsed().as_secs_f64() * 1e3);
                        let end = p.t0.map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
                        p.ends.push(end);
                    }
                });
            }
        }
        _ => {}
    });
    if let Err(e) = r {
        eprintln!("PROBE: no rendering notifier: {e:?}");
    }
    run(ui.as_weak(), steps);
}

/// A measured window of `ms` from now: the steps run after this call land in it (switches).
pub fn window(label: &str, ms: u64) {
    PROBE.with(|p| *p.borrow_mut() = Probe { active: true, t0: Some(Instant::now()), ..Probe::default() });
    let (cpu0, label) = (thread_cpu_ns(), label.to_string());
    slint::Timer::single_shot(Duration::from_millis(ms), move || {
        let cpu = (thread_cpu_ns() - cpu0) as f64 / 1e6;
        let mut p = PROBE.with(|p| std::mem::take(&mut *p.borrow_mut()));
        let frames = p.renders.len();
        let sum: f64 = p.renders.iter().sum();
        let last = p.ends.last().copied().unwrap_or(0.0);
        let max = pct(&mut p.renders, 1.0);
        eprintln!("PROBE {label} switch frames={frames} render_ms sum={sum:.1} max={max:.1} | main_cpu_ms={cpu:.1} last_frame_at_ms={last:.0}");
    });
}

fn pct(v: &mut [f64], q: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn run(w: slint::Weak<AppWindow>, mut steps: VecDeque<String>) {
    while let Some(step) = steps.pop_front() {
        let parts: Vec<&str> = step.split(':').collect();
        let Some(ui) = w.upgrade() else { return };
        let f = |i: usize| parts.get(i).and_then(|s| s.parse::<f32>().ok()).unwrap_or(0.0);
        match parts[0] {
            "wait" => {
                let w2 = w.clone();
                return slint::Timer::single_shot(Duration::from_millis(f(1) as u64), move || run(w2, steps));
            }
            "accept" => ui.global::<crate::WorkspaceUi>().invoke_accept(),
            "close" => ui.global::<crate::ConnUi>().set_manager_open(false),
            "quit" => {
                let _ = slint::quit_event_loop();
            }
            "shot" => match ui.window().take_snapshot() {
                Ok(px) => {
                    let mut out = format!("P6\n{} {}\n255\n", px.width(), px.height()).into_bytes();
                    out.extend(px.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]));
                    let _ = std::fs::write(parts[1..].join(":"), out);
                }
                Err(e) => eprintln!("PROBE: snapshot: {e}"),
            },
            "vscroll" | "hscroll" | "hover" | "redraw" => {
                let kind = parts[0].to_string();
                let label = parts.get(1).copied().unwrap_or("").to_string();
                let (x, y, a, n) = match kind.as_str() {
                    "redraw" => (0.0, 0.0, 0.0, f(2) as usize),
                    _ => (f(2), f(3), f(4), f(5) as usize),
                };
                return interact(w.clone(), steps, kind, label, x, y, a, n);
            }
            other => eprintln!("PROBE: unknown step `{other}`"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn interact(w: slint::Weak<AppWindow>, steps: VecDeque<String>, kind: String, label: String, x: f32, y: f32, a: f32, n: usize) {
    PROBE.with(|p| *p.borrow_mut() = Probe { active: true, t0: Some(Instant::now()), ..Probe::default() });
    if let Some(ui) = w.upgrade() {
        if kind != "redraw" {
            ui.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y) });
        }
    }
    let (cpu0, wall0) = (thread_cpu_ns(), Instant::now());
    let i = Rc::new(Cell::new(0usize));
    let timer = Rc::new(slint::Timer::default());
    let (t2, w2) = (timer.clone(), w.clone());
    let steps = RefCell::new(Some(steps));
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = w2.upgrade() else { return };
        let k = i.get();
        i.set(k + 1);
        if k < n {
            let sign = if k < n / 2 { -1.0 } else { 1.0 };
            let ev = match kind.as_str() {
                "vscroll" => Some(WindowEvent::PointerScrolled { position: LogicalPosition::new(x, y), delta_x: 0.0, delta_y: sign * a }),
                "hscroll" => Some(WindowEvent::PointerScrolled { position: LogicalPosition::new(x, y), delta_x: sign * a, delta_y: 0.0 }),
                "hover" => Some(WindowEvent::PointerMoved { position: LogicalPosition::new(x, y + (a - y) * k as f32 / n.max(1) as f32) }),
                _ => None,
            };
            let t = Instant::now();
            match ev {
                Some(ev) => ui.window().dispatch_event(ev),
                None => ui.window().request_redraw(),
            }
            let ms = t.elapsed().as_secs_f64() * 1e3;
            PROBE.with(|p| p.borrow_mut().events.push(ms));
            return;
        }
        // Settle frames (the last event's frame) are counted, then report.
        if k < n + 12 {
            return;
        }
        t2.stop();
        let cpu = (thread_cpu_ns() - cpu0) as f64 / 1e6;
        let wall = wall0.elapsed().as_secs_f64() * 1e3;
        let mut p = PROBE.with(|p| std::mem::take(&mut *p.borrow_mut()));
        let frames = p.renders.len();
        let sum: f64 = p.renders.iter().sum();
        let ev_sum: f64 = p.events.iter().sum();
        let ev_max = p.events.iter().cloned().fold(0.0, f64::max);
        let (p50, p95, max) = (pct(&mut p.renders, 0.5), pct(&mut p.renders, 0.95), pct(&mut p.renders, 1.0));
        eprintln!(
            "PROBE {label} {kind} events={n} frames={frames} render_ms mean={:.2} p50={p50:.2} p95={p95:.2} max={max:.2} | event_ms mean={:.2} max={ev_max:.2} | main_cpu_ms={cpu:.0} per_event={:.2} wall_ms={wall:.0}",
            if frames > 0 { sum / frames as f64 } else { 0.0 },
            if n > 0 { ev_sum / n as f64 } else { 0.0 },
            if n > 0 { cpu / n as f64 } else { 0.0 },
        );
        if let Some(s) = steps.borrow_mut().take() {
            let w3 = w2.clone();
            slint::Timer::single_shot(Duration::from_millis(300), move || run(w3, s));
        }
    });
    // The timer lives on: its closure holds `t2` (debug-only; it stops itself).
}
