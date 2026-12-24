//! The corners of the window's cards: strips drawn here once, at the size they're shown, and kept. Their curve grows
//! gently out of the straight sides (continuous curvature, "G2"), which a plain `border-radius` doesn't do.

use std::cell::RefCell;
use std::collections::HashMap;

use slint::{Color, ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{ChatWindow, Shapes};

/// How far a corner reaches along its sides, in radii (see `corner`).
pub const REACH: f32 = 1.6;
/// Strips kept before starting afresh (a window being resized makes many).
const KEEP: usize = 400;

type Key = (i32, i32, i32, u32, u32, bool);

thread_local! {
    static CAPS: RefCell<HashMap<Key, Image>> = RefCell::new(HashMap::new());
}

pub fn install(ui: &ChatWindow) {
    let g = ui.global::<Shapes>();
    g.on_cap(|width, radius, line, fill, ink, bottom| {
        let key = (width, (radius * 16.0) as i32, line, fill.as_argb_encoded(), ink.as_argb_encoded(), bottom);
        CAPS.with_borrow_mut(|m| {
            if m.len() > KEEP {
                m.clear();
            }
            m.entry(key).or_insert_with(|| cap(width.max(1) as u32, radius, line as f32, fill, ink, bottom)).clone()
        })
    });
    g.set_glow(glow());
}

/// The corner at the top left of a shape at (0,0), as points from its side to its top, for radius 1.
fn corner() -> Vec<(f32, f32)> {
    let curves: [[(f32, f32); 4]; 3] = [
        [(0.0, 1.6), (0.0, 1.03995), (0.0, 0.75992), (0.10899, 0.54601)],
        [(0.10899, 0.54601), (0.20486, 0.35785), (0.35785, 0.20486), (0.54601, 0.10899)],
        [(0.54601, 0.10899), (0.75992, 0.0), (1.03995, 0.0), (1.6, 0.0)],
    ];
    // (the straight sides go on past the corner, so the last pixels are measured like the rest)
    let mut out = vec![(0.0, 4.0), (0.0, 1.6)];
    for [a, b, c, d] in curves {
        for k in 1..=14 {
            let t = k as f32 / 14.0;
            let u = 1.0 - t;
            let at = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
            out.push((at(a.0, b.0, c.0, d.0), at(a.1, b.1, c.1, d.1)));
        }
    }
    out.push((4.0, 0.0));
    out
}

/// How far (x, y) is inside the shape (negative: outside), near its corner.
fn inside(points: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let (mut best, mut side) = (f32::MAX, 1.0);
    for w in points.windows(2) {
        let ((ax, ay), (bx, by)) = (w[0], w[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0.0, 1.0);
        let (ex, ey) = (x - ax - t * dx, y - ay - t * dy);
        let d = ex * ex + ey * ey;
        if d < best {
            best = d;
            // (going up the side and along the top, the inside is at the right hand)
            side = if dx * ey - dy * ex >= 0.0 { 1.0 } else { -1.0 };
        }
    }
    best.sqrt() * side
}

/// The top (or bottom) strip of a card: `line` pixels of `ink` around `fill`, both opaque.
fn cap(width: u32, radius: f32, line: f32, fill: Color, ink: Color, bottom: bool) -> Image {
    let height = (radius * REACH).ceil().max(1.0) as u32;
    let points: Vec<(f32, f32)> = corner().into_iter().map(|(x, y)| (x * radius, y * radius)).collect();
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let all = buf.make_mut_slice();
    let rgb = |c: Color| [c.red() as f32, c.green() as f32, c.blue() as f32];
    let (f, l) = (rgb(fill), rgb(ink));
    // (premultiplied, as the renderer wants it)
    let pixel = |deep: f32| {
        let shape = (deep + 0.5).clamp(0.0, 1.0);
        let inner = (deep - line + 0.5).clamp(0.0, 1.0);
        let mix = |k: usize| ((l[k] * (1.0 - inner) + f[k] * inner) * shape).round() as u8;
        Rgba8Pixel { r: mix(0), g: mix(1), b: mix(2), a: (shape * 255.0).round() as u8 }
    };
    let corner_w = height.min(width.div_ceil(2));
    for y in 0..height {
        let row = if bottom { height - 1 - y } else { y } as usize * width as usize;
        let mid = pixel(y as f32 + 0.5);
        all[row..row + width as usize].fill(mid);
        for x in 0..corner_w {
            let p = pixel(inside(&points, x as f32 + 0.5, y as f32 + 0.5));
            all[row + x as usize] = p;
            all[row + (width - 1 - x) as usize] = p;
        }
    }
    Image::from_rgba8_premultiplied(buf)
}

/// A soft shadow around a rounded box, to be stretched (its edges are 40 wide; the box begins 24 in).
fn glow() -> Image {
    const N: u32 = 88;
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(N, N);
    let (mid, half, round, soft) = (N as f32 / 2.0, N as f32 / 2.0 - 24.0, 14.0, 9.0);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % N) as f32 + 0.5 - mid, (i as u32 / N) as f32 + 0.5 - mid);
        let (qx, qy) = (x.abs() - half + round, y.abs() - half + round);
        let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - round;
        // (a smooth fall from the edge out)
        let a = 1.0 / (1.0 + (d / soft * 2.2).exp()) * (1.0 - (d / 24.0).clamp(0.0, 1.0)).powi(2);
        *p = Rgba8Pixel { r: 0, g: 0, b: 0, a: (a * 255.0) as u8 };
    }
    let mut image = Image::from_rgba8_premultiplied(buf);
    image.set_nine_slice_edges(40, 40, 40, 40);
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strip_is_even_and_closed() {
        let (fill, ink) = (Color::from_rgb_u8(255, 255, 255), Color::from_rgb_u8(200, 190, 220));
        for (w, r) in [(300, 16.0), (300, 18.4), (60, 12.0)] {
            let top = cap(w, r, 1.0, fill, ink, false).to_rgba8_premultiplied().unwrap();
            let low = cap(w, r, 1.0, fill, ink, true).to_rgba8_premultiplied().unwrap();
            let (w, h) = (top.width() as usize, top.height() as usize);
            let at = |b: &SharedPixelBuffer<Rgba8Pixel>, x: usize, y: usize| b.as_slice()[y * w + x];
            for y in 0..h {
                for x in 0..w {
                    let p = at(&top, x, y);
                    assert_eq!(p, at(&top, w - 1 - x, y), "left and right alike");
                    assert_eq!(p, at(&low, x, h - 1 - y), "bottom like top");
                    assert!(p.r <= p.a && p.g <= p.a && p.b <= p.a);
                }
            }
            assert_eq!(at(&top, 0, 0).a, 0, "the very corner is empty");
            assert_eq!(at(&top, w / 2, 0), Rgba8Pixel { r: 200, g: 190, b: 220, a: 255 }, "the line on top");
            assert_eq!(at(&top, w / 2, h - 1), Rgba8Pixel { r: 255, g: 255, b: 255, a: 255 }, "filled inside");
            // its last row goes on as the straight side
            assert!(at(&top, 0, h - 1).a > 250 && at(&top, 0, h - 1).r < 205, "{:?}", at(&top, 0, h - 1));
            // the curve is the same seen from the side and from the top
            for k in 0..h.min(w / 2) {
                assert!(at(&top, k, 0).a.abs_diff(at(&top, 0, k).a) <= 2);
            }
        }
    }
}
