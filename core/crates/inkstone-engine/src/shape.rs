//! Photoshop-style parametric Shape Tool rasterizer and live preview state.
//! Computes analytical SDF + arc-length dashed/dotted strokes + arrowheads
//! across sparse 256×256 tiles and composites via the existing `paintWillow` kernel.

use std::collections::{HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, TAU};
use uuid::Uuid;

use crate::error::InkResult;
use crate::gpu_backend::{GpuBackend, GpuFormat};
use crate::selection::PixelMask;
use crate::types::{
    clamp_f32, tile_keys_in_rect, PaintGpu, PointF, RectF, ShapeDashStyle, ShapeKind,
    ShapeLineCap, ShapeMode, ShapeParams, ShapeStrokeAlign, TileKey, TILE_SIDE,
};

const ELLIPSE_LUT_STEPS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShapeTileUpdate<T> {
    Empty,
    #[allow(dead_code)]
    Unchanged(T),
    Updated(T),
}

/// Precomputed local-space geometry for a `ShapeParams`.
#[derive(Debug, Clone)]
pub struct PreparedShape {
    pub params: ShapeParams,
    cx: f32,
    cy: f32,
    hx: f32,
    hy: f32,
    cos_r: f32,
    sin_r: f32,
    corner_radius: f32,
    /// Precomputed polygon vertices (Triangle / Polygon / Star) in local space.
    poly_verts: Vec<PointF>,
    /// Cumulative arc-length at each vertex (length = poly_verts.len() + 1).
    poly_cum_len: Vec<f32>,
    poly_inset: f32,
    poly_perimeter: f32,
    /// Ellipse cumulative arc-length LUT (length = ELLIPSE_LUT_STEPS + 1).
    ellipse_cum_len: Vec<f32>,
    ellipse_perimeter: f32,
    /// Line geometry in local space (midpoint = origin, aligned along X or rotated in doc).
    #[allow(dead_code)]
    line_len: f32,
    line_half: f32,
    arrow_len: f32,
    arrow_half_w: f32,
    line_start_trim: f32,
    line_end_trim: f32,
    /// Effective stroke width and alpha compensation for sub-pixel lines.
    stroke_w: f32,
    stroke_cov_scale: f32,
    /// Effective document-space bounding box.
    pub bounds: RectF,
}

impl PreparedShape {
    pub fn new(params: ShapeParams) -> Self {
        let mut p = params;
        p.opacity = clamp_f32(p.opacity, 0.0, 1.0);
        p.fill_alpha = clamp_f32(p.fill_alpha, 0.0, 1.0);
        p.stroke_alpha = clamp_f32(p.stroke_alpha, 0.0, 1.0);
        p.polygon_sides = p.polygon_sides.clamp(3, 64);
        p.star_ratio = clamp_f32(p.star_ratio, 0.1, 1.0);
        p.stroke_width = p.stroke_width.max(0.0);
        if !p.rotation.is_finite() {
            p.rotation = 0.0;
        }

        let cx = p.x + p.width * 0.5;
        let cy = p.y + p.height * 0.5;
        let hx = p.width.abs() * 0.5;
        let hy = p.height.abs() * 0.5;
        let (sin_r, cos_r) = p.rotation.sin_cos();

        let raw_w = if p.kind == ShapeKind::Line {
            if p.stroke_width > 0.0 {
                p.stroke_width
            } else {
                1.0
            }
        } else {
            p.stroke_width
        };
        let (stroke_w, stroke_cov_scale) = if raw_w > 0.0 && raw_w < 1.0 {
            (1.0, raw_w)
        } else {
            (raw_w, 1.0)
        };

        let mut corner_radius = p.corner_radius.max(0.0);
        let mut poly_verts = Vec::new();
        let mut poly_cum_len = Vec::new();
        let mut poly_inset = 0.0;
        let mut poly_perimeter = 0.0;
        let mut ellipse_cum_len = Vec::new();
        let mut ellipse_perimeter = 0.0;
        let mut line_len = 0.0;
        let mut line_half = 0.0;
        let mut arrow_len = 0.0;
        let mut arrow_half_w = 0.0;
        let mut line_start_trim = 0.0;
        let mut line_end_trim = 0.0;

        let mut eff_cos = cos_r;
        let mut eff_sin = sin_r;
        let bounds = match p.kind {
            ShapeKind::Rectangle | ShapeKind::RoundedRectangle => {
                corner_radius = corner_radius.min(hx.min(hy));
                let pad = stroke_outset(&p, raw_w) + 2.0;
                rotated_box_bounds(cx, cy, hx + pad, hy + pad, cos_r, sin_r)
            }
            ShapeKind::Ellipse => {
                let mut cum = Vec::with_capacity(ELLIPSE_LUT_STEPS + 1);
                cum.push(0.0);
                let mut prev = PointF::new(hx, 0.0);
                let mut acc = 0.0f32;
                for i in 1..=ELLIPSE_LUT_STEPS {
                    let t = (i as f32) / (ELLIPSE_LUT_STEPS as f32) * TAU;
                    let cur = PointF::new(hx * t.cos(), hy * t.sin());
                    acc += prev.distance(cur);
                    cum.push(acc);
                    prev = cur;
                }
                ellipse_perimeter = acc;
                ellipse_cum_len = cum;
                let pad = stroke_outset(&p, raw_w) + 2.0;
                rotated_box_bounds(cx, cy, hx + pad, hy + pad, cos_r, sin_r)
            }
            ShapeKind::Triangle | ShapeKind::Polygon => {
                let raw_verts = build_polygon_vertices(p.kind, hx, hy, p.polygon_sides, p.star_ratio);
                if raw_verts.len() >= 3 {
                    let max_r = estimate_max_poly_radius(&raw_verts).min(hx.min(hy));
                    corner_radius = corner_radius.min(max_r * 0.95);
                    if corner_radius > 0.01 {
                        // Scale polygon slightly inward so rounded offset stays near nominal bounds.
                        poly_inset = corner_radius;
                        let sx = if hx > poly_inset + 0.5 {
                            (hx - poly_inset) / hx
                        } else {
                            0.1
                        };
                        let sy = if hy > poly_inset + 0.5 {
                            (hy - poly_inset) / hy
                        } else {
                            0.1
                        };
                        let scale = sx.min(sy);
                        poly_verts = raw_verts
                            .into_iter()
                            .map(|v| PointF::new(v.x * scale, v.y * scale))
                            .collect();
                    } else {
                        poly_verts = raw_verts;
                    }
                    poly_cum_len = Vec::with_capacity(poly_verts.len() + 1);
                    poly_cum_len.push(0.0);
                    let mut acc = 0.0f32;
                    for i in 0..poly_verts.len() {
                        let a = poly_verts[i];
                        let b = poly_verts[(i + 1) % poly_verts.len()];
                        acc += a.distance(b);
                        poly_cum_len.push(acc);
                    }
                    poly_perimeter = acc;
                }
                let pad = stroke_outset(&p, raw_w) + 2.0;
                rotated_box_bounds(cx, cy, hx + pad, hy + pad, cos_r, sin_r)
            }
            ShapeKind::Line => {
                // Base vector from (x, y) to (x + width, y + height), rotated around midpoint.
                let dx0 = p.width * 0.5;
                let dy0 = p.height * 0.5;
                let rdx = dx0 * cos_r - dy0 * sin_r;
                let rdy = dx0 * sin_r + dy0 * cos_r;
                line_len = (rdx * rdx + rdy * rdy).sqrt() * 2.0;
                line_half = line_len * 0.5;
                if line_len > 1e-4 {
                    eff_cos = (rdx * 2.0) / line_len;
                    eff_sin = (rdy * 2.0) / line_len;
                } else {
                    eff_cos = 1.0;
                    eff_sin = 0.0;
                }
                if p.arrow_start || p.arrow_end {
                    arrow_len = (raw_w * 4.2).max(12.0).min(line_len.max(12.0) * 0.85);
                    arrow_half_w = (raw_w * 2.1).max(5.5);
                    let trim = arrow_len * 0.82;
                    if p.arrow_start {
                        line_start_trim = trim.min(line_half);
                    }
                    if p.arrow_end {
                        line_end_trim = trim.min(line_half);
                    }
                }
                let half_extent_x = line_half + raw_w + 2.0;
                let half_extent_y = (raw_w * 0.5).max(arrow_half_w) + 2.0;
                rotated_box_bounds(cx, cy, half_extent_x, half_extent_y, eff_cos, eff_sin)
            }
        };

        Self {
            params: p,
            cx,
            cy,
            hx,
            hy,
            cos_r: eff_cos,
            sin_r: eff_sin,
            corner_radius,
            poly_verts,
            poly_cum_len,
            poly_inset,
            poly_perimeter,
            ellipse_cum_len,
            ellipse_perimeter,
            line_len,
            line_half,
            arrow_len,
            arrow_half_w,
            line_start_trim,
            line_end_trim,
            stroke_w,
            stroke_cov_scale,
            bounds,
        }
    }

    #[inline]
    fn to_local(&self, px: f32, py: f32) -> (f32, f32) {
        let dx = px - self.cx;
        let dy = py - self.cy;
        (
            dx * self.cos_r + dy * self.sin_r,
            -dx * self.sin_r + dy * self.cos_r,
        )
    }

    #[inline]
    pub fn has_fill(&self) -> bool {
        self.params.kind != ShapeKind::Line
            && self.params.fill_enabled
            && self.params.fill_alpha > 0.0
            && self.params.opacity > 0.0
            && self.hx > 0.0
            && self.hy > 0.0
    }

    #[inline]
    pub fn has_stroke(&self) -> bool {
        if self.params.opacity <= 0.0 {
            return false;
        }
        if self.params.kind == ShapeKind::Line {
            return self.stroke_w > 0.0
                && self.stroke_cov_scale > 0.0
                && (self.params.stroke_enabled && self.params.stroke_alpha > 0.0
                    || self.params.fill_enabled && self.params.fill_alpha > 0.0);
        }
        self.params.stroke_enabled
            && self.params.stroke_width > 0.0
            && self.params.stroke_alpha > 0.0
            && self.hx > 0.0
            && self.hy > 0.0
    }

    /// Returns `(color, alpha * opacity)` for line strokes (falls back to fill color if stroke disabled).
    #[inline]
    pub fn effective_line_ink(&self) -> ([f32; 3], f32) {
        if self.params.stroke_enabled && self.params.stroke_alpha > 0.0 {
            (
                [
                    self.params.stroke_color.r,
                    self.params.stroke_color.g,
                    self.params.stroke_color.b,
                ],
                self.params.stroke_alpha * self.params.opacity * self.stroke_cov_scale,
            )
        } else {
            (
                [
                    self.params.fill_color.r,
                    self.params.fill_color.g,
                    self.params.fill_color.b,
                ],
                self.params.fill_alpha * self.params.opacity * self.stroke_cov_scale,
            )
        }
    }

    /// Signed distance at local coordinate `(lx, ly)` for closed shapes.
    #[inline]
    fn closed_sdf(&self, lx: f32, ly: f32) -> f32 {
        match self.params.kind {
            ShapeKind::Rectangle | ShapeKind::RoundedRectangle => {
                sdf_rounded_box(lx, ly, self.hx, self.hy, self.corner_radius)
            }
            ShapeKind::Ellipse => sdf_ellipse(lx, ly, self.hx, self.hy),
            ShapeKind::Triangle | ShapeKind::Polygon => {
                if self.poly_verts.len() < 3 {
                    return 1e6;
                }
                sdf_polygon(lx, ly, &self.poly_verts) - self.poly_inset
            }
            ShapeKind::Line => 1e6,
        }
    }

    /// Perimeter and arc-length coordinate `s` at local point `(lx, ly)` for dashed/dotted strokes.
    fn closed_arc_length(&self, lx: f32, ly: f32) -> (f32, f32) {
        match self.params.kind {
            ShapeKind::Rectangle | ShapeKind::RoundedRectangle => {
                arc_length_rounded_box(lx, ly, self.hx, self.hy, self.corner_radius)
            }
            ShapeKind::Ellipse => arc_length_ellipse(lx, ly, self.hx, self.hy, &self.ellipse_cum_len, self.ellipse_perimeter),
            ShapeKind::Triangle | ShapeKind::Polygon => {
                arc_length_polygon(lx, ly, &self.poly_verts, &self.poly_cum_len, self.poly_perimeter)
            }
            ShapeKind::Line => (0.0, 0.0),
        }
    }

    #[inline]
    fn eval_closed_coverages(&self, px: f32, py: f32, want_fill: bool, want_stroke: bool) -> (f32, f32) {
        let (lx, ly) = self.to_local(px, py);
        let sdf = self.closed_sdf(lx, ly);

        let fill_cov = if want_fill {
            clamp_f32(0.5 - sdf, 0.0, 1.0)
        } else {
            0.0
        };

        let stroke_cov = if want_stroke {
            let sw = self.stroke_w;
            let hw = sw * 0.5;
            let d_band = match self.params.stroke_align {
                ShapeStrokeAlign::Center => sdf.abs() - hw,
                ShapeStrokeAlign::Inside => (sdf + hw).abs() - hw,
                ShapeStrokeAlign::Outside => (sdf - hw).abs() - hw,
            };
            let d_final = if self.params.stroke_dash == ShapeDashStyle::Solid {
                d_band
            } else {
                let (s, perim) = self.closed_arc_length(lx, ly);
                apply_dash_pattern(
                    d_band,
                    s,
                    perim,
                    sw,
                    self.params.stroke_dash,
                    self.params.stroke_cap,
                    true,
                )
            };
            clamp_f32(0.5 - d_final, 0.0, 1.0)
        } else {
            0.0
        };

        (fill_cov, stroke_cov)
    }

    #[inline]
    fn eval_line_coverage(&self, px: f32, py: f32) -> f32 {
        let (lx, ly) = self.to_local(px, py);
        let hw = self.stroke_w * 0.5;
        let x0 = -self.line_half + self.line_start_trim;
        let x1 = self.line_half - self.line_end_trim;

        let mut best_d = 1e6f32;

        if x1 >= x0 {
            let seg_len = x1 - x0;
            let d_band = match self.params.stroke_cap {
                ShapeLineCap::Butt => {
                    let dx = (x0 - lx).max(lx - x1).max(0.0);
                    let dy = ly.abs() - hw;
                    let dx_c = dx;
                    dx_c.max(dy).min(0.0) + dx_c.max(0.0).hypot(dy.max(0.0))
                }
                ShapeLineCap::Round => {
                    let cx = clamp_f32(lx, x0, x1);
                    (lx - cx).hypot(ly) - hw
                }
                ShapeLineCap::Square => {
                    let dx = (x0 - hw - lx).max(lx - (x1 + hw)).max(0.0);
                    let dy = ly.abs() - hw;
                    dx.max(dy).min(0.0) + dx.max(0.0).hypot(dy.max(0.0))
                }
            };
            let d_shaft = if self.params.stroke_dash == ShapeDashStyle::Solid || seg_len < 1e-3 {
                d_band
            } else {
                let s = lx - x0;
                apply_dash_pattern(
                    d_band,
                    s,
                    seg_len,
                    self.stroke_w,
                    self.params.stroke_dash,
                    self.params.stroke_cap,
                    false,
                )
            };
            best_d = best_d.min(d_shaft);
        }

        if self.params.arrow_end && self.arrow_len > 0.0 {
            let tip_x = self.line_half;
            let base_x = tip_x - self.arrow_len;
            let verts = [
                PointF::new(tip_x, 0.0),
                PointF::new(base_x, -self.arrow_half_w),
                PointF::new(base_x, self.arrow_half_w),
            ];
            best_d = best_d.min(sdf_polygon(lx, ly, &verts));
        }

        if self.params.arrow_start && self.arrow_len > 0.0 {
            let tip_x = -self.line_half;
            let base_x = tip_x + self.arrow_len;
            let verts = [
                PointF::new(tip_x, 0.0),
                PointF::new(base_x, self.arrow_half_w),
                PointF::new(base_x, -self.arrow_half_w),
            ];
            best_d = best_d.min(sdf_polygon(lx, ly, &verts));
        }

        clamp_f32(0.5 - best_d, 0.0, 1.0)
    }

    /// Evaluates selection-mode coverage (closed interior or line+arrow silhouette).
    #[inline]
    pub fn eval_selection_coverage(&self, px: f32, py: f32) -> f32 {
        if self.params.kind == ShapeKind::Line {
            self.eval_line_coverage(px, py)
        } else {
            let (lx, ly) = self.to_local(px, py);
            clamp_f32(0.5 - self.closed_sdf(lx, ly), 0.0, 1.0)
        }
    }
}

#[inline]
fn stroke_outset(p: &ShapeParams, raw_w: f32) -> f32 {
    if !p.stroke_enabled || raw_w <= 0.0 {
        return 0.0;
    }
    match p.stroke_align {
        ShapeStrokeAlign::Inside => 0.0,
        ShapeStrokeAlign::Center => raw_w * 0.5,
        ShapeStrokeAlign::Outside => raw_w,
    }
}

fn rotated_box_bounds(cx: f32, cy: f32, hx: f32, hy: f32, cos_r: f32, sin_r: f32) -> RectF {
    let rx = hx * cos_r.abs() + hy * sin_r.abs();
    let ry = hx * sin_r.abs() + hy * cos_r.abs();
    RectF::new(cx - rx, cy - ry, rx * 2.0, ry * 2.0)
}

fn build_polygon_vertices(
    kind: ShapeKind,
    hx: f32,
    hy: f32,
    sides: i32,
    star_ratio: f32,
) -> Vec<PointF> {
    if hx <= 1e-4 || hy <= 1e-4 {
        return Vec::new();
    }
    if kind == ShapeKind::Triangle {
        return vec![
            PointF::new(0.0, -hy),
            PointF::new(hx, hy),
            PointF::new(-hx, hy),
        ];
    }
    let n = sides.clamp(3, 64) as usize;
    let is_star = star_ratio < 0.999;
    let count = if is_star { n * 2 } else { n };
    let mut raw = Vec::with_capacity(count);
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;

    for i in 0..count {
        let angle = -FRAC_PI_2 + (i as f32) / (count as f32) * TAU;
        let r = if is_star && i % 2 == 1 {
            star_ratio
        } else {
            1.0
        };
        let x = r * angle.cos();
        let y = r * angle.sin();
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
        raw.push(PointF::new(x, y));
    }

    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    let rx = ((max_x - min_x) * 0.5).max(1e-5);
    let ry = ((max_y - min_y) * 0.5).max(1e-5);

    raw.into_iter()
        .map(|v| PointF::new((v.x - cx) / rx * hx, (v.y - cy) / ry * hy))
        .collect()
}

fn estimate_max_poly_radius(verts: &[PointF]) -> f32 {
    let mut min_edge = f32::INFINITY;
    for i in 0..verts.len() {
        min_edge = min_edge.min(verts[i].distance(verts[(i + 1) % verts.len()]));
    }
    min_edge * 0.45
}

#[inline]
fn sdf_rounded_box(lx: f32, ly: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = lx.abs() - (hx - r);
    let qy = ly.abs() - (hy - r);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

#[inline]
fn sdf_ellipse(lx: f32, ly: f32, rx: f32, ry: f32) -> f32 {
    if rx <= 1e-4 || ry <= 1e-4 {
        return lx.abs().max(ly.abs());
    }
    // Fast accurate gradient-normalized implicit ellipse SDF.
    let nx = lx / rx;
    let ny = ly / ry;
    let k0 = nx.hypot(ny);
    if k0 < 1e-6 {
        return -rx.min(ry);
    }
    let gx = lx / (rx * rx);
    let gy = ly / (ry * ry);
    let k1 = gx.hypot(gy);
    if k1 < 1e-6 {
        return -rx.min(ry);
    }
    k0 * (k0 - 1.0) / k1
}

#[inline]
fn sdf_polygon(px: f32, py: f32, verts: &[PointF]) -> f32 {
    let n = verts.len();
    let mut d2 = f32::INFINITY;
    let mut s = 1.0f32;
    let mut prev = verts[n - 1];
    for &cur in verts {
        let ex = prev.x - cur.x;
        let ey = prev.y - cur.y;
        let wx = px - cur.x;
        let wy = py - cur.y;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-10 {
            clamp_f32((wx * ex + wy * ey) / denom, 0.0, 1.0)
        } else {
            0.0
        };
        let bx = wx - ex * t;
        let by = wy - ey * t;
        d2 = d2.min(bx * bx + by * by);

        let c0 = py >= cur.y;
        let c1 = py < prev.y;
        let c2 = ex * wy > ey * wx;
        if (c0 && c1 && c2) || (!c0 && !c1 && !c2) {
            s = -s;
        }
        prev = cur;
    }
    s * d2.sqrt()
}

fn arc_length_rounded_box(lx: f32, ly: f32, hx: f32, hy: f32, r: f32) -> (f32, f32) {
    let straight_w = (hx - r).max(0.0) * 2.0;
    let straight_h = (hy - r).max(0.0) * 2.0;
    let arc_len = FRAC_PI_2 * r;
    let perim = 2.0 * (straight_w + straight_h) + 4.0 * arc_len;
    if perim <= 1e-4 {
        return (0.0, 0.0);
    }

    // Perimeter traversal starting at top-left straight start, going clockwise.
    let inner_x = hx - r;
    let inner_y = hy - r;
    let ax = lx.abs();
    let ay = ly.abs();

    let s = if ly <= -inner_y && lx >= -inner_x && lx <= inner_x {
        lx + inner_x
    } else if lx > inner_x && ly < -inner_y {
        let ang = (ly + inner_y).atan2(lx - inner_x) + FRAC_PI_2;
        straight_w + clamp_f32(ang, 0.0, FRAC_PI_2) * r
    } else if lx >= inner_x && ly >= -inner_y && ly <= inner_y {
        straight_w + arc_len + (ly + inner_y)
    } else if lx > inner_x && ly > inner_y {
        let ang = (ly - inner_y).atan2(lx - inner_x);
        straight_w + arc_len + straight_h + clamp_f32(ang, 0.0, FRAC_PI_2) * r
    } else if ly >= inner_y && lx >= -inner_x && lx <= inner_x {
        straight_w + 2.0 * arc_len + straight_h + (inner_x - lx)
    } else if lx < -inner_x && ly > inner_y {
        let ang = (ly - inner_y).atan2(lx + inner_x) - FRAC_PI_2;
        2.0 * straight_w + 2.0 * arc_len + straight_h + clamp_f32(ang, 0.0, FRAC_PI_2) * r
    } else if lx <= -inner_x && ly >= -inner_y && ly <= inner_y {
        2.0 * straight_w + 3.0 * arc_len + straight_h + (inner_y - ly)
    } else if lx < -inner_x && ly < -inner_y {
        let mut ang = (ly + inner_y).atan2(lx + inner_x) + std::f32::consts::PI;
        if ang > FRAC_PI_2 {
            ang = FRAC_PI_2;
        }
        2.0 * straight_w + 3.0 * arc_len + 2.0 * straight_h + clamp_f32(ang, 0.0, FRAC_PI_2) * r
    } else {
        // Interior fallback: project to nearest axis-aligned edge.
        let dx_edge = (hx - ax).max(0.0);
        let dy_edge = (hy - ay).max(0.0);
        if dy_edge <= dx_edge {
            if ly <= 0.0 {
                clamp_f32(lx + inner_x, 0.0, straight_w)
            } else {
                straight_w + 2.0 * arc_len + straight_h + clamp_f32(inner_x - lx, 0.0, straight_w)
            }
        } else if lx >= 0.0 {
            straight_w + arc_len + clamp_f32(ly + inner_y, 0.0, straight_h)
        } else {
            2.0 * straight_w + 3.0 * arc_len + straight_h + clamp_f32(inner_y - ly, 0.0, straight_h)
        }
    };

    (s, perim)
}

fn arc_length_ellipse(
    lx: f32,
    ly: f32,
    rx: f32,
    ry: f32,
    cum_len: &[f32],
    perim: f32,
) -> (f32, f32) {
    if perim <= 1e-4 || cum_len.len() < 2 {
        return (0.0, 0.0);
    }
    let mut theta = (ly / ry.max(1e-4)).atan2(lx / rx.max(1e-4));
    if theta < 0.0 {
        theta += TAU;
    }
    let f = theta / TAU * ((cum_len.len() - 1) as f32);
    let idx = (f.floor() as usize).min(cum_len.len() - 2);
    let frac = f - (idx as f32);
    let s = cum_len[idx] + (cum_len[idx + 1] - cum_len[idx]) * frac;
    (s, perim)
}

fn arc_length_polygon(
    px: f32,
    py: f32,
    verts: &[PointF],
    cum_len: &[f32],
    perim: f32,
) -> (f32, f32) {
    let n = verts.len();
    if n < 3 || perim <= 1e-4 || cum_len.len() <= n {
        return (0.0, 0.0);
    }
    let mut best_d2 = f32::INFINITY;
    let mut best_s = 0.0f32;
    for i in 0..n {
        let a = verts[i];
        let b = verts[(i + 1) % n];
        let ex = b.x - a.x;
        let ey = b.y - a.y;
        let denom = ex * ex + ey * ey;
        let t = if denom > 1e-10 {
            clamp_f32(((px - a.x) * ex + (py - a.y) * ey) / denom, 0.0, 1.0)
        } else {
            0.0
        };
        let cx = a.x + ex * t;
        let cy = a.y + ey * t;
        let d2 = (px - cx) * (px - cx) + (py - cy) * (py - cy);
        if d2 < best_d2 {
            best_d2 = d2;
            let seg = cum_len[i + 1] - cum_len[i];
            best_s = cum_len[i] + seg * t;
        }
    }
    (best_s, perim)
}

#[inline]
fn apply_dash_pattern(
    d_band: f32,
    s: f32,
    total_len: f32,
    sw: f32,
    dash: ShapeDashStyle,
    cap: ShapeLineCap,
    closed: bool,
) -> f32 {
    let (raw_on, raw_gap) = match dash {
        ShapeDashStyle::Solid => return d_band,
        ShapeDashStyle::Dashed => ((sw * 4.0).max(6.0), (sw * 2.5).max(4.0)),
        ShapeDashStyle::Dotted => (0.0f32, (sw * 2.0).max(3.5)),
    };
    let raw_period = (raw_on + raw_gap).max(1.0);
    let period = if closed && total_len > raw_period {
        // Fit an integer number of dashes around closed paths so seams never break.
        let count = (total_len / raw_period).round().max(1.0);
        total_len / count
    } else {
        raw_period
    };
    let scale = period / raw_period;
    let on = raw_on * scale;
    let half_on = on * 0.5;
    let s_mod = s.rem_euclid(period);
    let dist_along = (s_mod - half_on).abs() - half_on;

    if dash == ShapeDashStyle::Dotted || cap == ShapeLineCap::Round {
        let d_out = d_band.max(0.0).hypot(dist_along.max(0.0));
        let d_in = d_band.max(dist_along).min(0.0);
        d_out + d_in
    } else if cap == ShapeLineCap::Square {
        d_band.max(dist_along - sw * 0.5)
    } else {
        d_band.max(dist_along)
    }
}

/// Rasterizes shape coverage for a single 256×256 tile into optional `fill_out` / `stroke_out` buffers.
/// Returns `(has_fill_pixels, fill_all_solid, has_stroke_pixels, stroke_all_solid)`.
pub fn rasterize_shape_tile<T: Clone>(
    shape: &PreparedShape,
    key: TileKey,
    limits: RectF,
    selection: Option<&PixelMask<T>>,
    fill_buf: &mut [u8],
    stroke_buf: &mut [u8],
) -> (bool, bool, bool, bool) {
    let tile_rect = key.rect();
    let clipped = tile_rect.intersection(limits).intersection(shape.bounds);
    if clipped.is_empty() {
        return (false, false, false, false);
    }

    let sel_uniform = selection.and_then(|s| s.tile_uniform(tile_rect));
    if sel_uniform == Some(0) {
        return (false, false, false, false);
    }

    let is_line = shape.params.kind == ShapeKind::Line;
    let want_fill = !is_line && shape.has_fill();
    let want_stroke = shape.has_stroke();
    if !want_fill && !want_stroke {
        return (false, false, false, false);
    }

    let tx0 = tile_rect.x;
    let ty0 = tile_rect.y;
    let ix0 = ((clipped.min_x() - tx0).floor() as i32).clamp(0, TILE_SIDE) as usize;
    let ix1 = ((clipped.max_x() - tx0).ceil() as i32).clamp(0, TILE_SIDE) as usize;
    let iy0 = ((clipped.min_y() - ty0).floor() as i32).clamp(0, TILE_SIDE) as usize;
    let iy1 = ((clipped.max_y() - ty0).ceil() as i32).clamp(0, TILE_SIDE) as usize;
    if ix1 <= ix0 || iy1 <= iy0 {
        return (false, false, false, false);
    }

    let unclipped_full = ix0 == 0 && ix1 == TILE_SIDE as usize && iy0 == 0 && iy1 == TILE_SIDE as usize;
    let sel_full = selection.is_none() || sel_uniform == Some(255);

    // Fast path for huge closed rectangles/ellipses/polygons whose entire tile is strictly inside the interior.
    if !is_line && unclipped_full && sel_full {
        let mut max_sdf = f32::NEG_INFINITY;
        let mut min_sdf = f32::INFINITY;
        for &(cx, cy) in &[
            (tx0 + 0.5, ty0 + 0.5),
            (tx0 + 255.5, ty0 + 0.5),
            (tx0 + 0.5, ty0 + 255.5),
            (tx0 + 255.5, ty0 + 255.5),
        ] {
            let (lx, ly) = shape.to_local(cx, cy);
            let d = shape.closed_sdf(lx, ly);
            max_sdf = max_sdf.max(d);
            min_sdf = min_sdf.min(d);
        }
        // Only safe for convex shapes (rectangle, rounded rect, ellipse, triangle, convex polygon).
        let is_convex = !matches!(shape.params.kind, ShapeKind::Polygon) || shape.params.star_ratio >= 0.999;
        if is_convex && max_sdf < -(shape.stroke_w + 4.0) {
            if want_fill {
                return (true, true, false, false);
            }
            return (false, false, false, false);
        }
        if is_convex && min_sdf > shape.stroke_w + 4.0 {
            return (false, false, false, false);
        }
    }

    let side = TILE_SIDE as usize;
    if want_fill {
        fill_buf.fill(0);
    }
    if want_stroke {
        stroke_buf.fill(0);
    }

    let mut any_fill = false;
    let mut all_fill_solid = want_fill && unclipped_full;
    let mut any_stroke = false;
    let mut all_stroke_solid = want_stroke && unclipped_full;

    for ly in iy0..iy1 {
        let py = ty0 + (ly as f32) + 0.5;
        let row = ly * side;
        for lx in ix0..ix1 {
            let px = tx0 + (lx as f32) + 0.5;
            if is_line {
                let c = shape.eval_line_coverage(px, py);
                let v = (c * 255.0).round() as u8;
                if v != 0 {
                    stroke_buf[row + lx] = v;
                    any_stroke = true;
                }
                if v != 255 {
                    all_stroke_solid = false;
                }
            } else {
                let (fc, sc) = shape.eval_closed_coverages(px, py, want_fill, want_stroke);
                if want_fill {
                    let v = (fc * 255.0).round() as u8;
                    if v != 0 {
                        fill_buf[row + lx] = v;
                        any_fill = true;
                    }
                    if v != 255 {
                        all_fill_solid = false;
                    }
                }
                if want_stroke {
                    let v = (sc * 255.0).round() as u8;
                    if v != 0 {
                        stroke_buf[row + lx] = v;
                        any_stroke = true;
                    }
                    if v != 255 {
                        all_stroke_solid = false;
                    }
                }
            }
        }
    }

    if let Some(sel) = selection {
        if any_fill {
            if !sel.apply_to_tile(tile_rect, fill_buf) {
                any_fill = false;
                all_fill_solid = false;
            } else if sel_uniform != Some(255) {
                all_fill_solid = false;
            }
        }
        if any_stroke {
            if !sel.apply_to_tile(tile_rect, stroke_buf) {
                any_stroke = false;
                all_stroke_solid = false;
            } else if sel_uniform != Some(255) {
                all_stroke_solid = false;
            }
        }
    }

    (any_fill, all_fill_solid && any_fill, any_stroke, all_stroke_solid && any_stroke)
}

/// Rasterizes shape interior / line silhouette directly into a tight selection byte buffer.
pub fn rasterize_shape_selection(params: &ShapeParams, doc_bounds: RectF) -> Option<(Vec<u8>, RectF)> {
    let shape = PreparedShape::new(*params);
    let region = shape.bounds.integral().intersection(doc_bounds);
    if region.is_empty() {
        return None;
    }
    let x0 = region.min_x() as i32;
    let y0 = region.min_y() as i32;
    let w = region.width as i32;
    let h = region.height as i32;
    if w <= 0 || h <= 0 {
        return None;
    }
    let mut out = vec![0u8; (w as usize) * (h as usize)];
    let mut any = false;
    for ry in 0..h {
        let py = (y0 + ry) as f32 + 0.5;
        let row = (ry as usize) * (w as usize);
        for rx in 0..w {
            let px = (x0 + rx) as f32 + 0.5;
            let cov = shape.eval_selection_coverage(px, py);
            let v = (cov * 255.0).round() as u8;
            if v != 0 {
                out[row + rx as usize] = v;
                any = true;
            }
        }
    }
    if any {
        Some((out, RectF::new(x0 as f32, y0 as f32, w as f32, h as f32)))
    } else {
        None
    }
}

/// Live parametric shape preview state cached per 256×256 tile.
pub struct ShapePreview<T: Clone> {
    pub shape: PreparedShape,
    pub target_layer: Uuid,
    pub on_mask: bool,
    pub revision: u64,
    pub selection_id: Option<u64>,
    alpha_locked: bool,
    fill_flags: u32,
    stroke_flags: u32,
    limits: RectF,
    solid_mask: Option<T>,
    pub tiles: HashMap<TileKey, T>,
    pub display_tiles: HashMap<TileKey, T>,
    pending: HashSet<TileKey>,
    fill_buf: Vec<u8>,
    stroke_buf: Vec<u8>,
}

impl<T: Clone> ShapePreview<T> {
    pub fn new(
        params: ShapeParams,
        target_layer: Uuid,
        revision: u64,
        selection_id: Option<u64>,
        on_mask: bool,
        layer_alpha_lock: bool,
        doc_bounds: RectF,
        selection_bounds: Option<RectF>,
    ) -> Self {
        let shape = PreparedShape::new(params);
        let is_layer_mode = params.mode == ShapeMode::ShapeLayer;
        let alpha_locked = if is_layer_mode {
            false
        } else {
            on_mask || layer_alpha_lock
        };
        let use_pigment = params.pigment && !(on_mask && !is_layer_mode);
        let flags = PaintGpu::flags(alpha_locked, false, use_pigment);
        let limits = if !is_layer_mode {
            match selection_bounds {
                Some(sb) => doc_bounds.intersection(sb),
                None => doc_bounds,
            }
        } else {
            doc_bounds
        };
        let pending: HashSet<TileKey> = tile_keys_in_rect(shape.bounds, limits).into_iter().collect();

        Self {
            shape,
            target_layer,
            on_mask: !is_layer_mode && on_mask,
            revision,
            selection_id: if is_layer_mode { None } else { selection_id },
            alpha_locked,
            fill_flags: flags,
            stroke_flags: flags,
            limits,
            solid_mask: None,
            tiles: HashMap::new(),
            display_tiles: HashMap::new(),
            pending,
            fill_buf: vec![0u8; (TILE_SIDE * TILE_SIDE) as usize],
            stroke_buf: vec![0u8; (TILE_SIDE * TILE_SIDE) as usize],
        }
    }

    pub fn is_current(
        &self,
        editing_mask: bool,
        active: Uuid,
        revision: u64,
        selection_id: Option<u64>,
    ) -> bool {
        if self.shape.params.mode == ShapeMode::ShapeLayer {
            active == self.target_layer && revision == self.revision
        } else {
            editing_mask == self.on_mask
                && active == self.target_layer
                && revision == self.revision
                && selection_id == self.selection_id
        }
    }

    pub fn take_pending(&mut self, viewport: Option<RectF>) -> Vec<TileKey> {
        let updating: Vec<TileKey> = match viewport {
            Some(view) => self
                .pending
                .iter()
                .copied()
                .filter(|k| view.intersects(k.rect()))
                .collect(),
            None => self.pending.iter().copied().collect(),
        };
        for k in &updating {
            self.pending.remove(k);
        }
        updating
    }

    fn ensure_solid_mask<G: GpuBackend<Texture = T>>(
        &mut self,
        gpu: &G,
        batch: &mut G::Batch,
    ) -> InkResult<T> {
        if let Some(ref tex) = self.solid_mask {
            return Ok(tex.clone());
        }
        let tex = gpu.alloc_texture(
            TILE_SIDE as u32,
            TILE_SIDE as u32,
            GpuFormat::R8Unorm,
            false,
        )?;
        gpu.fill_tex(batch, &tex, [1.0, 0.0, 0.0, 0.0]);
        self.solid_mask = Some(tex.clone());
        Ok(tex)
    }

    pub(crate) fn render_tile_status<G: GpuBackend<Texture = T>>(
        &mut self,
        key: TileKey,
        original: Option<&T>,
        selection: Option<&PixelMask<T>>,
        gpu: &G,
        batch: &mut G::Batch,
    ) -> InkResult<ShapeTileUpdate<T>> {
        let is_layer_mode = self.shape.params.mode == ShapeMode::ShapeLayer;
        let effective_sel = if is_layer_mode { None } else { selection };
        if !is_layer_mode && self.alpha_locked && original.is_none() {
            self.tiles.remove(&key);
            self.display_tiles.remove(&key);
            return Ok(ShapeTileUpdate::Empty);
        }

        let (any_fill, fill_solid, any_stroke, stroke_solid) = rasterize_shape_tile(
            &self.shape,
            key,
            self.limits,
            effective_sel,
            &mut self.fill_buf,
            &mut self.stroke_buf,
        );
        if !any_fill && !any_stroke {
            self.tiles.remove(&key);
            self.display_tiles.remove(&key);
            return Ok(ShapeTileUpdate::Empty);
        }

        let empty = gpu.empty_tile();
        let base_src = if is_layer_mode {
            &empty
        } else {
            original.unwrap_or(&empty)
        };

        let result = match self.tiles.get(&key) {
            Some(existing) => existing.clone(),
            None => gpu.alloc_tile()?,
        };

        let mut current_src: Option<T> = None;

        if any_fill {
            let mask_tex = if fill_solid {
                self.ensure_solid_mask(gpu, batch)?
            } else {
                let m = gpu.alloc_texture(
                    TILE_SIDE as u32,
                    TILE_SIDE as u32,
                    GpuFormat::R8Unorm,
                    false,
                )?;
                gpu.upload_r8_in_batch(
                    batch,
                    &m,
                    TILE_SIDE as u32,
                    TILE_SIDE as u32,
                    &self.fill_buf,
                    TILE_SIDE as usize,
                )?;
                m
            };
            let fc = self.shape.params.fill_color;
            let fill_rgb = if self.on_mask {
                let g = fc.grayscale();
                [g.r, g.g, g.b]
            } else {
                [fc.r, fc.g, fc.b]
            };
            let ink = [
                fill_rgb[0],
                fill_rgb[1],
                fill_rgb[2],
                self.shape.params.fill_alpha * self.shape.params.opacity,
            ];
            let target = if any_stroke {
                gpu.alloc_tile()?
            } else {
                result.clone()
            };
            gpu.dispatch_paint_willow(batch, &target, base_src, &mask_tex, ink, self.fill_flags);
            current_src = Some(target);
        }

        if any_stroke {
            let mask_tex = if stroke_solid {
                self.ensure_solid_mask(gpu, batch)?
            } else {
                let m = gpu.alloc_texture(
                    TILE_SIDE as u32,
                    TILE_SIDE as u32,
                    GpuFormat::R8Unorm,
                    false,
                )?;
                gpu.upload_r8_in_batch(
                    batch,
                    &m,
                    TILE_SIDE as u32,
                    TILE_SIDE as u32,
                    &self.stroke_buf,
                    TILE_SIDE as usize,
                )?;
                m
            };
            let (raw_rgb, raw_a) = if self.shape.params.kind == ShapeKind::Line {
                self.shape.effective_line_ink()
            } else {
                let sc = self.shape.params.stroke_color;
                (
                    [sc.r, sc.g, sc.b],
                    self.shape.params.stroke_alpha * self.shape.params.opacity,
                )
            };
            let stroke_rgb = if self.on_mask {
                let l = 0.2126 * raw_rgb[0] + 0.7152 * raw_rgb[1] + 0.0722 * raw_rgb[2];
                [l, l, l]
            } else {
                raw_rgb
            };
            let ink = [stroke_rgb[0], stroke_rgb[1], stroke_rgb[2], raw_a];
            let src_ref = current_src.as_ref().unwrap_or(base_src);
            gpu.dispatch_paint_willow(batch, &result, src_ref, &mask_tex, ink, self.stroke_flags);
        }

        self.tiles.insert(key, result.clone());
        Ok(ShapeTileUpdate::Updated(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::InkColor;

    fn sample_tile(params: ShapeParams) -> (Vec<u8>, Vec<u8>) {
        let shape = PreparedShape::new(params);
        let mut fill = vec![0u8; (TILE_SIDE * TILE_SIDE) as usize];
        let mut stroke = vec![0u8; (TILE_SIDE * TILE_SIDE) as usize];
        rasterize_shape_tile::<u8>(
            &shape,
            TileKey::new(0, 0),
            RectF::new(0.0, 0.0, 256.0, 256.0),
            None,
            &mut fill,
            &mut stroke,
        );
        (fill, stroke)
    }

    #[test]
    fn rectangle_and_rounded_rectangle_corners() {
        let rect = ShapeParams {
            kind: ShapeKind::Rectangle,
            x: 20.0,
            y: 20.0,
            width: 100.0,
            height: 80.0,
            fill_enabled: true,
            ..Default::default()
        };
        let (fill, _) = sample_tile(rect);
        assert_eq!(fill[60 * 256 + 70], 255, "center should be opaque");
        assert_eq!(fill[21 * 256 + 21], 255, "sharp corner should be filled");

        let rrect = ShapeParams {
            kind: ShapeKind::RoundedRectangle,
            corner_radius: 20.0,
            ..rect
        };
        let (rfill, _) = sample_tile(rrect);
        assert_eq!(rfill[60 * 256 + 70], 255, "center should be opaque");
        assert_eq!(rfill[21 * 256 + 21], 0, "rounded corner outside arc should be transparent");
    }

    #[test]
    fn ellipse_triangle_polygon_and_star_rasterize() {
        for (kind, sides, star) in [
            (ShapeKind::Ellipse, 5, 1.0),
            (ShapeKind::Triangle, 3, 1.0),
            (ShapeKind::Polygon, 6, 1.0),
            (ShapeKind::Polygon, 5, 0.45),
        ] {
            let p = ShapeParams {
                kind,
                x: 40.0,
                y: 40.0,
                width: 160.0,
                height: 160.0,
                polygon_sides: sides,
                star_ratio: star,
                fill_enabled: true,
                fill_color: InkColor::new(0.2, 0.5, 0.9),
                ..Default::default()
            };
            let (fill, _) = sample_tile(p);
            assert!(fill[120 * 256 + 120] > 200, "center of {kind:?} (star={star}) should be filled");
            assert_eq!(fill[10 * 256 + 10], 0, "far corner should be empty");
        }
    }

    #[test]
    fn line_with_arrows_and_dashed_stroke() {
        let line = ShapeParams {
            kind: ShapeKind::Line,
            x: 30.0,
            y: 120.0,
            width: 180.0,
            height: 0.0,
            stroke_width: 6.0,
            stroke_enabled: true,
            arrow_start: true,
            arrow_end: true,
            ..Default::default()
        };
        let (_, stroke) = sample_tile(line);
        assert!(stroke[120 * 256 + 120] > 200, "line midpoint should be drawn");
        // Arrowhead spreads vertically near tip (x=200..205)
        assert!(stroke[113 * 256 + 195] > 128, "end arrowhead wing should be filled");

        let dashed = ShapeParams {
            kind: ShapeKind::Rectangle,
            x: 20.0,
            y: 20.0,
            width: 180.0,
            height: 100.0,
            fill_enabled: false,
            stroke_enabled: true,
            stroke_width: 4.0,
            stroke_dash: ShapeDashStyle::Dashed,
            ..Default::default()
        };
        let (_, dstroke) = sample_tile(dashed);
        let top_edge: Vec<u8> = (30..190).map(|x| dstroke[20 * 256 + x]).collect();
        assert!(top_edge.iter().any(|&v| v > 200), "dashed stroke must have solid segments");
        assert!(top_edge.iter().any(|&v| v == 0), "dashed stroke must have gaps");
    }

    #[test]
    fn stroke_alignment_inside_center_outside() {
        let base = ShapeParams {
            kind: ShapeKind::Rectangle,
            x: 60.0,
            y: 60.0,
            width: 100.0,
            height: 100.0,
            fill_enabled: false,
            stroke_enabled: true,
            stroke_width: 10.0,
            ..Default::default()
        };
        let (_, inside) = sample_tile(ShapeParams {
            stroke_align: ShapeStrokeAlign::Inside,
            ..base
        });
        assert_eq!(inside[110 * 256 + 56], 0, "inside stroke must not bleed outside x=60");
        assert_eq!(inside[110 * 256 + 64], 255, "inside stroke must fill x=64");

        let (_, outside) = sample_tile(ShapeParams {
            stroke_align: ShapeStrokeAlign::Outside,
            ..base
        });
        assert_eq!(outside[110 * 256 + 56], 255, "outside stroke must fill x=56");
        assert_eq!(outside[110 * 256 + 64], 0, "outside stroke must not bleed inside x=64");
    }
}
