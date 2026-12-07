//! Phase 4 performance gate measurement (roadmap): 25,000 docs × 40 fields.
//!
//! Run (release, prints a report):
//!   cargo test -p lumio-grid --release --test perf -- --ignored --nocapture
//!
//! Headless but *rendering*: a custom platform with Slint's software renderer draws every frame
//! into a memory buffer (full repaint, 1100×700), so frame times include layout, row
//! instantiation, our row/cell building and rasterization — on the CPU. The app renders with
//! femtovg/GPU, so on-screen frames should be cheaper; these numbers are an upper bound.
//!
//! Data path as in the app: the page arrives as Canonical ExtJSON text (the core's `Vec<RawDoc>`),
//! is copied into a `DocStore` and dropped. At the end the same page is parsed into `Vec<Doc>`
//! (the representation before the store) to show what that would cost on this run.

use std::rc::Rc;
use std::time::{Duration, Instant};

use lumio_grid::{DataTableGrid, DocStore};
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};

#[path = "support/synthetic.rs"]
mod synthetic;

slint::include_modules!();

const W: u32 = 1100;
const H: u32 = 700;

struct PerfPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for PerfPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

/// Resident set size in KiB (`VmRSS` of /proc/self/status; Linux only).
fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or(0)
}

fn mib(kib: u64) -> f64 {
    kib as f64 / 1024.0
}

struct Renderer {
    window: Rc<MinimalSoftwareWindow>,
    buf: Vec<PremultipliedRgbaColor>,
}

impl Renderer {
    /// Process timers/change handlers and draw one full frame; returns whether anything was drawn.
    fn frame(&mut self) -> bool {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();
        let buf = &mut self.buf;
        self.window.draw_if_needed(|r| {
            r.render(buf, W as usize);
        })
    }
}

fn stats(mut v: Vec<f64>) -> (f64, f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = v.iter().sum::<f64>() / v.len() as f64;
    let p95 = v[((v.len() as f64 * 0.95) as usize).min(v.len() - 1)];
    (avg, p95, *v.last().unwrap())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[test]
#[ignore = "perf measurement; run in release with --ignored --nocapture"]
fn grid_perf_25k_x_40() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(PerfPlatform { window: window.clone(), start: Instant::now() })).unwrap();
    let rss_start = rss_kib();

    let t = Instant::now();
    let raw = synthetic::synthetic_raw_docs(25_000, 40);
    let gen = t.elapsed();
    let raw_bytes: usize = raw.iter().map(String::len).sum();
    let rss_docs = rss_kib();

    // ── for comparison: the same page parsed into Vec<Doc> (the representation before the store);
    // measured first and freed again, so it does not reuse memory freed by the grid.
    let parsed: Vec<lumio_domain::doc::Doc> = raw.iter().map(|t| serde_json::from_str(t).unwrap()).collect();
    let rss_parsed = rss_kib();
    assert_eq!(parsed.len(), 25_000);
    drop(parsed);
    let rss_before_parsed = rss_docs;
    let rss_parsed_freed = rss_kib();

    let ui = GridDemo::new().unwrap();
    window.set_size(PhysicalSize::new(W, H));
    ui.show().unwrap();
    let mut r = Renderer { window: window.clone(), buf: vec![PremultipliedRgbaColor::default(); (W * H) as usize] };
    let grid = DataTableGrid::new();
    ui.set_table_header(grid.header_model());
    ui.set_table_rows(grid.rows_model());
    ui.set_table_selected(grid.selected_model());
    ui.set_table_state(grid.state_model());
    let g = grid.clone();
    ui.on_table_event(move |e| g.handle_event(e));
    r.frame();
    let rss_window = rss_kib();

    // ── first page: store + model build + first rendered frame ──────────────────────────────
    let rss_before_store = rss_kib();
    let t = Instant::now();
    let store = Rc::new(DocStore::from_raw(&raw));
    let store_time = t.elapsed();
    let rss_store = rss_kib();
    drop(raw);
    let rss_input_dropped = rss_kib();
    let t1 = Instant::now();
    grid.set_store(store.clone(), None, None);
    let build = t1.elapsed();
    r.frame();
    let first_frame_total = t.elapsed();
    // A second frame catches the viewport echo (`changed scroll-seq`) re-laying out the window.
    let t2 = Instant::now();
    r.frame();
    let second = t2.elapsed();
    let rss_first = rss_kib();
    let cols = grid.core().layout().len();
    let window_cols = grid.core().window().len();
    let vh = grid.core().rows.viewport_h;
    assert_eq!(ui.get_table_rows().row_count(), 25_000);

    // ── jump to middle / end ────────────────────────────────────────────────────────────────
    let t = Instant::now();
    grid.scroll_to_row(12_500);
    r.frame();
    let to_middle = t.elapsed();
    let sy_mid = grid.core().rows.scroll_y;
    let t = Instant::now();
    grid.scroll_to_row(24_999);
    r.frame();
    let to_end = t.elapsed();
    let sy_end = grid.core().rows.scroll_y;
    grid.scroll_to_row(0);
    r.frame();

    // ── continuous wheel scrolling (vertical, then horizontal) ──────────────────────────────
    let pos = LogicalPosition::new(500.0, 300.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos });
    let mut vframes = Vec::new();
    for _ in 0..300 {
        let t = Instant::now();
        ui.window().dispatch_event(WindowEvent::PointerScrolled { position: pos, delta_x: 0.0, delta_y: -120.0 });
        r.frame();
        vframes.push(ms(t.elapsed()));
    }
    let sy_after_wheel = grid.core().rows.scroll_y;
    let mut hframes = Vec::new();
    for _ in 0..100 {
        let t = Instant::now();
        ui.window().dispatch_event(WindowEvent::PointerScrolled { position: pos, delta_x: -60.0, delta_y: 0.0 });
        r.frame();
        hframes.push(ms(t.elapsed()));
    }
    let sx_after_wheel = grid.core().rows.scroll_x;
    // Keyboard: 200 × Down arrow (cursor follows, rows re-notified, scroll requests)
    ui.invoke_focus_table();
    let down = char::from(slint::platform::Key::DownArrow).to_string();
    let mut kframes = Vec::new();
    for _ in 0..200 {
        let t = Instant::now();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: down.clone().into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: down.clone().into() });
        r.frame();
        kframes.push(ms(t.elapsed()));
    }
    let rss_end = rss_kib();
    let cached = store.cached();


    let (va, vp, vm) = stats(vframes);
    let (ha, hp, hm) = stats(hframes);
    let (ka, kp, km) = stats(kframes);
    println!("\n=== lumio-grid perf: 25,000 docs × 40 fields ({cols} columns after flattening), {W}×{H} software render ===");
    println!("generate docs (test data, not part of the grid)  {:>8.1} ms", ms(gen));
    println!("DocStore::from_raw (copy {:.1} MiB of text)      {:>8.1} ms", raw_bytes as f64 / 1048576.0, ms(store_time));
    println!("set_store (path scan + widths + models)          {:>8.1} ms", ms(build));
    println!("first page = from_raw + set_store + first frame  {:>8.1} ms", ms(first_frame_total));
    println!("second frame (viewport echo)                     {:>8.1} ms", ms(second));
    println!("visible unpinned column window                   {window_cols} of {cols} (viewport h {vh} px)");
    println!("jump to middle (row 12,500) + frame              {:>8.1} ms (scroll_y {sy_mid})", ms(to_middle));
    println!("jump to end (row 24,999) + frame                 {:>8.1} ms (scroll_y {sy_end})", ms(to_end));
    println!("wheel scroll vertical   300 × 120px: avg {va:.2} ms, p95 {vp:.2} ms, max {vm:.2} ms → {:.0} fps avg (scroll_y {sy_after_wheel})", 1000.0 / va);
    println!("wheel scroll horizontal 100 ×  60px: avg {ha:.2} ms, p95 {hp:.2} ms, max {hm:.2} ms → {:.0} fps avg (scroll_x {sx_after_wheel})", 1000.0 / ha);
    println!("keyboard Down × 200:              avg {ka:.2} ms, p95 {kp:.2} ms, max {km:.2} ms");
    println!("RSS start                                        {:>8.1} MiB", mib(rss_start));
    println!("RSS after input page (Vec<String>, freed later)  {:>8.1} MiB (+{:.1})", mib(rss_docs), mib(rss_docs - rss_start));
    println!("RSS after window + empty grid                    {:>8.1} MiB (+{:.1})", mib(rss_window), mib(rss_window.saturating_sub(rss_parsed_freed)));
    println!("RSS after DocStore::from_raw                     {:>8.1} MiB (+{:.1}; store heap {:.1} MiB)", mib(rss_store), mib(rss_store.saturating_sub(rss_before_store)), store.heap_bytes() as f64 / 1048576.0);
    println!("RSS after dropping the input page                {:>8.1} MiB ({:+.1})", mib(rss_input_dropped), mib(rss_input_dropped) - mib(rss_store));
    println!("RSS after first page                             {:>8.1} MiB (+{:.1})", mib(rss_first), mib(rss_first.saturating_sub(rss_input_dropped)));
    println!("RSS after all scrolling                          {:>8.1} MiB (+{:.1}; {cached} docs cached)", mib(rss_end), mib(rss_end.saturating_sub(rss_first)));
    println!("for comparison, same page parsed to Vec<Doc>     +{:.1} MiB (RSS after freeing it {:.1} MiB)", mib(rss_parsed.saturating_sub(rss_before_parsed)), mib(rss_parsed_freed));
    assert!(sy_end > sy_mid && sy_mid > 0.0, "jumps scrolled");
    assert!(sy_after_wheel > 0.0 && sx_after_wheel > 0.0, "wheel scrolled");
}
