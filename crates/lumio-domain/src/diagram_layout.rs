//! Geometry and static SVG output for the database relationship diagram. Port of `diagramLayout.ts`.
use std::collections::HashMap;

use crate::js_compat::js_num_str;
use crate::namespaces::locale_compare;

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramEdge {
    pub id: String,
    pub from: String,
    pub path: String,
    pub to: String,
    pub many: bool,
    pub score: f64,
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiagramNode {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub fields: Vec<String>,
}

pub const NODE_W: f64 = 190.0;
const HEAD_H: f64 = 28.0;
const ROW_H: f64 = 17.0;
const MAX_FIELD_ROWS: usize = 6;
const GAP_X: f64 = 70.0;
const GAP_Y: f64 = 50.0;
const PAD: f64 = 24.0;

fn node_height(fields: usize) -> f64 {
    HEAD_H + fields.min(MAX_FIELD_ROWS + 1) as f64 * ROW_H + 8.0
}

/// Grid layout: collections with the most edges first, filling rows left to right.
pub fn layout_grid<S: AsRef<str>>(collections: &[S], edges: &[DiagramEdge]) -> Vec<DiagramNode> {
    let mut degree: HashMap<&str, usize> = collections.iter().map(|c| (c.as_ref(), 0)).collect();
    let mut fields: HashMap<&str, Vec<String>> = collections.iter().map(|c| (c.as_ref(), vec![])).collect();
    for e in edges {
        *degree.entry(e.from.as_str()).or_default() += 1;
        if e.to != e.from {
            *degree.entry(e.to.as_str()).or_default() += 1;
        }
        if let Some(list) = fields.get_mut(e.from.as_str()) {
            if !list.contains(&e.path) {
                list.push(e.path.clone());
            }
        }
    }
    let mut order: Vec<&str> = collections.iter().map(AsRef::as_ref).collect();
    order.sort_by(|a, b| degree[b].cmp(&degree[a]).then_with(|| locale_compare(a, b)));
    let cols = ((order.len() as f64).sqrt().ceil() as usize).max(1);
    let mut nodes = Vec::new();
    let mut y = PAD;
    for row in order.chunks(cols) {
        let hs: Vec<f64> = row.iter().map(|c| node_height(fields[c].len())).collect();
        for (i, name) in row.iter().enumerate() {
            nodes.push(DiagramNode {
                name: (*name).to_string(),
                x: PAD + i as f64 * (NODE_W + GAP_X),
                y,
                w: NODE_W,
                h: hs[i],
                fields: fields[name].clone(),
            });
        }
        y += hs.iter().copied().fold(f64::NEG_INFINITY, f64::max) + GAP_Y;
    }
    nodes
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeGeometry {
    /// SVG path data.
    pub d: String,
    pub mid: (f64, f64),
    /// End point and arrow angle in degrees.
    pub end: (f64, f64, f64),
}

/// Curve from the source node to the target node, leaving/entering on the sides that face each other.
pub fn edge_geometry(a: &DiagramNode, b: &DiagramNode) -> EdgeGeometry {
    let n = js_num_str;
    if a.name == b.name {
        let x = a.x + a.w;
        let (y1, y2) = (a.y + 14.0, a.y + 34.0);
        return EdgeGeometry {
            d: format!("M {} {} C {} {} {} {} {} {}", n(x), n(y1), n(x + 40.0), n(y1 - 8.0), n(x + 40.0), n(y2 + 8.0), n(x), n(y2)),
            mid: (x + 30.0, (y1 + y2) / 2.0),
            end: (x, y2, 180.0),
        };
    }
    let acx = a.x + a.w / 2.0;
    let bcx = b.x + b.w / 2.0;
    let overlap_x = (acx - bcx).abs() < (a.w + b.w) / 2.0;
    let (sx, sy, ex, ey, c1x, c1y, c2x, c2y, angle);
    if overlap_x {
        let down = b.y >= a.y;
        sx = acx;
        ex = bcx;
        sy = if down { a.y + a.h } else { a.y };
        ey = if down { b.y } else { b.y + b.h };
        let k = ((ey - sy).abs() / 2.0).max(30.0);
        c1x = sx;
        c2x = ex;
        c1y = sy + if down { k } else { -k };
        c2y = ey + if down { -k } else { k };
        angle = if down { 90.0 } else { -90.0 };
    } else {
        let right = bcx > acx;
        sx = if right { a.x + a.w } else { a.x };
        ex = if right { b.x } else { b.x + b.w };
        sy = a.y + a.h / 2.0;
        ey = b.y + b.h / 2.0;
        let k = ((ex - sx).abs() / 2.0).max(30.0);
        c1y = sy;
        c2y = ey;
        c1x = sx + if right { k } else { -k };
        c2x = ex + if right { -k } else { k };
        angle = if right { 0.0 } else { 180.0 };
    }
    let mid = ((sx + 3.0 * c1x + 3.0 * c2x + ex) / 8.0, (sy + 3.0 * c1y + 3.0 * c2y + ey) / 8.0);
    EdgeGeometry {
        d: format!("M {} {} C {} {} {} {} {} {}", n(sx), n(sy), n(c1x), n(c1y), n(c2x), n(c2y), n(ex), n(ey)),
        mid,
        end: (ex, ey, angle),
    }
}

/// Canvas size `(w, h)` holding every node.
pub fn diagram_bounds(nodes: &[DiagramNode]) -> (f64, f64) {
    let (mut w, mut h) = (0.0f64, 0.0f64);
    for n in nodes {
        w = w.max(n.x + n.w + 60.0);
        h = h.max(n.y + n.h);
    }
    (w + PAD, h + PAD)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Standalone SVG document (fixed light palette, no CSS variables) for export.
pub fn build_svg(nodes: &[DiagramNode], edges: &[DiagramEdge]) -> String {
    let n = js_num_str;
    let by_name: HashMap<&str, &DiagramNode> = nodes.iter().map(|x| (x.name.as_str(), x)).collect();
    let (w, h) = diagram_bounds(nodes);
    let mut parts = vec![
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" font-family=\"sans-serif\" font-size=\"12\">",
            w = n(w),
            h = n(h)
        ),
        "<defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\"><path d=\"M 0 0 L 10 5 L 0 10 z\" fill=\"#64748b\"/></marker></defs>".to_string(),
        format!("<rect width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>", n(w), n(h)),
    ];
    for e in edges {
        let (Some(a), Some(b)) = (by_name.get(e.from.as_str()), by_name.get(e.to.as_str())) else { continue };
        let g = edge_geometry(a, b);
        let dash = if e.confirmed { "" } else { " stroke-dasharray=\"5 4\"" };
        parts.push(format!("<path d=\"{}\" fill=\"none\" stroke=\"#64748b\" stroke-width=\"1.5\"{dash} marker-end=\"url(#arrow)\"/>", g.d));
        parts.push(format!(
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" fill=\"#475569\" font-size=\"10\">{}{}</text>",
            n(g.mid.0),
            n(g.mid.1 - 4.0),
            esc(&e.path),
            if e.many { " [ ]" } else { "" }
        ));
    }
    for nd in nodes {
        parts.push(format!(
            "<g><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"6\" fill=\"#f8fafc\" stroke=\"#94a3b8\"/>",
            n(nd.x),
            n(nd.y),
            n(nd.w),
            n(nd.h)
        ));
        parts.push(format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"6\" fill=\"#e2e8f0\"/>",
            n(nd.x),
            n(nd.y),
            n(nd.w),
            n(HEAD_H)
        ));
        parts.push(format!(
            "<text x=\"{}\" y=\"{}\" font-weight=\"600\" fill=\"#0f172a\">{}</text>",
            n(nd.x + 10.0),
            n(nd.y + 18.0),
            esc(&nd.name)
        ));
        for (i, f) in nd.fields.iter().take(MAX_FIELD_ROWS).enumerate() {
            parts.push(format!(
                "<text x=\"{}\" y=\"{}\" fill=\"#475569\">{}</text>",
                n(nd.x + 10.0),
                n(nd.y + HEAD_H + 13.0 + i as f64 * ROW_H),
                esc(f)
            ));
        }
        if nd.fields.len() > MAX_FIELD_ROWS {
            parts.push(format!(
                "<text x=\"{}\" y=\"{}\" fill=\"#94a3b8\">+{}</text>",
                n(nd.x + 10.0),
                n(nd.y + HEAD_H + 13.0 + MAX_FIELD_ROWS as f64 * ROW_H),
                nd.fields.len() - MAX_FIELD_ROWS
            ));
        }
        parts.push("</g>".into());
    }
    parts.push("</svg>".into());
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(from: &str, path: &str, to: &str, confirmed: bool) -> DiagramEdge {
        DiagramEdge { id: format!("{from}.{path}->{to}"), from: from.into(), path: path.into(), to: to.into(), many: false, score: 1.0, confirmed }
    }

    #[test]
    fn most_connected_first_without_overlap() {
        let nodes = layout_grid(&["a", "b", "c", "d", "e"], &[edge("b", "aId", "a", false), edge("c", "aId", "a", false), edge("d", "bId", "b", false)]);
        assert_eq!(nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["a", "b", "c", "d", "e"]);
        let mut xs: Vec<i64> = nodes.iter().map(|n| n.x as i64).collect();
        xs.sort_unstable();
        xs.dedup();
        assert_eq!(xs.len(), 3);
        for (i, n) in nodes.iter().enumerate() {
            for m in &nodes[i + 1..] {
                let apart = n.x + n.w <= m.x || m.x + m.w <= n.x || n.y + n.h <= m.y || m.y + m.h <= n.y;
                assert!(apart);
            }
        }
        assert_eq!(nodes.iter().find(|n| n.name == "b").unwrap().fields, ["aId"]);
    }

    #[test]
    fn no_collections() {
        let none: [&str; 0] = [];
        assert!(layout_grid(&none, &[]).is_empty());
    }

    fn node(name: &str, x: f64) -> DiagramNode {
        DiagramNode { name: name.into(), x, y: 0.0, w: NODE_W, h: 60.0, fields: vec![] }
    }

    #[test]
    fn connects_facing_sides_and_loops() {
        let (a, b) = (node("a", 0.0), node("b", 400.0));
        assert!(edge_geometry(&a, &b).d.starts_with("M 190 30"));
        assert!(edge_geometry(&b, &a).d.starts_with("M 400 30"));
        assert!(edge_geometry(&a, &a).d.starts_with("M 190 "));
    }

    #[test]
    fn vertical_edge_control_distance() {
        let a = node("a", 0.0);
        let b = DiagramNode { y: 300.0, ..node("b", 0.0) };
        // Overlapping columns: leaves the bottom, k = max(30, |300 - 60| / 2) = 120.
        assert_eq!(edge_geometry(&a, &b).d, "M 95 60 C 95 180 95 180 95 300");
        let near = DiagramNode { y: 80.0, ..node("b", 0.0) };
        assert_eq!(edge_geometry(&a, &near).d, "M 95 60 C 95 90 95 50 95 80");
    }

    #[test]
    fn standalone_escaped_svg() {
        let a = DiagramNode { name: "a<b>".into(), fields: vec!["x&y".into()], ..node("a", 0.0) };
        let nodes = vec![a, node("b", 400.0)];
        let svg = build_svg(&nodes, &[edge("a<b>", "x&y", "b", false), edge("a<b>", "z", "b", true)]);
        assert!(svg.starts_with("<svg xmlns="));
        assert!(svg.contains("a&lt;b&gt;"));
        assert!(svg.contains("x&amp;y"));
        assert_eq!(svg.matches("stroke-dasharray").count(), 1);
        assert!(diagram_bounds(&nodes).0 > 590.0);
    }
}
