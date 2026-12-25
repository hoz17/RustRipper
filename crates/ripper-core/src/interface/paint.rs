//! Draws rectangles with images, and the shapes of letters, into a picture.

use std::sync::Arc;

use glam::{Affine2, Vec2, Vec4, vec2};
use rayon::prelude::*;

use crate::texture::Image;

/// A picture which is being drawn. The colors are multiplied with their alpha.
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pixels: Vec<Vec4>,
}

/// The part of the picture in which something can be seen
#[derive(Clone)]
pub struct Clip {
    /// The corners with the smallest and the largest numbers, in pixels
    pub min: Vec2,
    pub max: Vec2,
    /// How much of each pixel is visible, for masks with a shape
    pub mask: Option<Arc<Vec<f32>>>,
}

impl Clip {
    /// Leaves only what is also in another rectangle.
    pub fn within(&self, min: Vec2, max: Vec2) -> Clip {
        Clip { min: self.min.max(min), max: self.max.min(max), mask: self.mask.clone() }
    }
}

/// A rectangle by its corners with the smallest and the largest numbers
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub min: Vec2,
    pub max: Vec2,
}

impl Rect {
    pub fn size(&self) -> Vec2 {
        self.max - self.min
    }

    /// The smallest upright rectangle around this one after it was moved
    pub fn moved(&self, matrix: Affine2) -> Rect {
        let corners = [self.min, self.max, vec2(self.min.x, self.max.y), vec2(self.max.x, self.min.y)].map(|c| matrix.transform_point2(c));
        corners.iter().fold(Rect { min: corners[0], max: corners[0] }, |all, &c| Rect { min: all.min.min(c), max: all.max.max(c) })
    }
}

impl Canvas {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, pixels: vec![Vec4::ZERO; width * height] }
    }

    /// Everything is visible.
    pub fn whole(&self) -> Clip {
        Clip { min: Vec2::ZERO, max: vec2(self.width as f32, self.height as f32), mask: None }
    }

    /// The rows and columns of pixels which a shape can change
    fn range(&self, bounds: Rect, clip: &Clip) -> Option<(usize, usize, usize, usize)> {
        let min = bounds.min.max(clip.min).max(Vec2::ZERO).floor();
        let max = bounds.max.min(clip.max).min(vec2(self.width as f32, self.height as f32)).ceil();
        // This is also false for numbers which are not a number.
        (min.x < max.x && min.y < max.y).then_some((min.x as usize, min.y as usize, max.x as usize, max.y as usize))
    }

    /// Mixes colors with the ones which are there. The function gets the center of each pixel, and returns a color which is
    /// multiplied with its alpha.
    fn blend(&mut self, bounds: Rect, clip: &Clip, color: impl Fn(Vec2) -> Vec4 + Sync) {
        let Some((left, top, right, bottom)) = self.range(bounds, clip) else { return };
        let width = self.width;
        self.pixels[top * width..bottom * width].par_chunks_mut(width).enumerate().for_each(|(row, pixels)| {
            let y = top + row;
            for (x, pixel) in pixels.iter_mut().enumerate().take(right).skip(left) {
                let center = vec2(x as f32 + 0.5, y as f32 + 0.5);
                // The edges of the visible part are soft.
                let inside = (center - clip.min + 0.5).min(clip.max - center + 0.5).clamp(Vec2::ZERO, Vec2::ONE);
                let mut visible = inside.x * inside.y;
                if let Some(mask) = &clip.mask {
                    visible *= mask[y * width + x];
                }
                if visible > 0.0 {
                    let color = color(center) * visible;
                    *pixel = color + *pixel * (1.0 - color.w);
                }
            }
        });
    }

    /// Draws a rectangle. The matrix moves its points to pixels, and the function gives the color of each point.
    pub fn rectangle(&mut self, matrix: Affine2, rect: Rect, clip: &Clip, color: impl Fn(Vec2) -> Vec4 + Sync) {
        let size = rect.size();
        let determinant = matrix.matrix2.determinant();
        if !(determinant.abs() > 1e-9 && size.x > 0.0 && size.y > 0.0) {
            return;
        }
        let back = matrix.inverse();
        // How many pixels one unit has in each direction
        let scale = vec2(determinant.abs() / matrix.matrix2.y_axis.length(), determinant.abs() / matrix.matrix2.x_axis.length());
        let bounds = rect.moved(matrix);
        let bounds = Rect { min: bounds.min - 1.0, max: bounds.max + 1.0 };
        self.blend(bounds, clip, |pixel| {
            let point = back.transform_point2(pixel);
            // The edges are soft, which also makes turned rectangles smooth.
            let inside = ((point - rect.min).min(rect.max - point) * scale + 0.5).clamp(Vec2::ZERO, (size * scale).min(Vec2::ONE));
            let covered = inside.x * inside.y;
            if covered <= 0.0 { Vec4::ZERO } else { color(point.clamp(rect.min, rect.max)) * covered }
        });
    }

    /// Fills the inside of closed lines. The points are pixels.
    pub fn shape(&mut self, lines: &[(Vec2, Vec2)], clip: &Clip, color: impl Fn(Vec2) -> Vec4 + Sync) {
        let Some(&(first, _)) = lines.first() else { return };
        let bounds = lines
            .iter()
            .fold(Rect { min: first, max: first }, |all, (a, b)| Rect { min: all.min.min(*a).min(*b), max: all.max.max(*a).max(*b) });
        let Some((left, top, right, bottom)) = self.range(bounds, &self.whole()) else { return };
        let (width, height) = (right - left, bottom - top);
        // Each line adds how much of the pixels on its right side it covers. The sum of a row is the inside.
        let mut covered = vec![0.0f32; (width + 2) * height];
        let start = vec2(left as f32, top as f32);
        for &(a, b) in lines {
            add_line(&mut covered, width, height, a - start, b - start);
        }
        for row in covered.chunks_mut(width + 2) {
            let mut sum = 0.0;
            for value in row {
                sum += *value;
                *value = sum.abs().min(1.0);
            }
        }
        let bounds = Rect { min: start, max: vec2(right as f32, bottom as f32) };
        self.blend(bounds, clip, |pixel| {
            let (x, y) = (pixel.x as usize - left, pixel.y as usize - top);
            let covered = covered[y * (width + 2) + x];
            if covered > 0.0 { color(pixel) * covered } else { Vec4::ZERO }
        });
    }

    /// Which pixels are covered. Unity shows everything where a mask is not completely transparent. Here, the outermost edge
    /// is a bit softer.
    pub fn into_mask(self) -> Vec<f32> {
        self.pixels.into_iter().map(|p| (p.w * 64.0).min(1.0)).collect()
    }

    /// The picture as an image, of which the colors are not multiplied anymore
    pub fn into_image(self) -> Image {
        let mut image = Image::new(self.width, self.height);
        for (bytes, color) in image.pixels.chunks_exact_mut(4).zip(&self.pixels) {
            let alpha = color.w.clamp(0.0, 1.0);
            if alpha > 0.0 {
                let color = (color.truncate() / alpha).clamp(glam::Vec3::ZERO, glam::Vec3::ONE).extend(alpha) * 255.0 + 0.5;
                bytes.copy_from_slice(&color.to_array().map(|c| c as u8));
            }
        }
        image
    }
}

/// Adds the area on the right side of a line to each pixel, in the way of the program font-rs.
fn add_line(covered: &mut [f32], width: usize, height: usize, a: Vec2, b: Vec2) {
    if a.y == b.y || !(a.is_finite() && b.is_finite()) {
        return;
    }
    let (direction, a, b) = if a.y < b.y { (1.0, a, b) } else { (-1.0, b, a) };
    let slope = (b.x - a.x) / (b.y - a.y);
    let mut x = if a.y < 0.0 { a.x - a.y * slope } else { a.x };
    for y in a.y.max(0.0) as usize..height.min(b.y.ceil().max(0.0) as usize) {
        let line = y * (width + 2);
        let part = (y as f32 + 1.0).min(b.y) - (y as f32).max(a.y);
        let next = x + slope * part;
        let area = part * direction;
        let limit = |x: f32| x.clamp(0.0, width as f32);
        let (first, last) = if x < next { (limit(x), limit(next)) } else { (limit(next), limit(x)) };
        let (start, end) = (first.floor(), last.ceil());
        let index = start as usize;
        if end <= start + 1.0 {
            // The line stays in one pixel.
            let middle = 0.5 * (first + last) - start;
            covered[line + index] += area * (1.0 - middle);
            covered[line + index + 1] += area * middle;
        } else {
            let slant = 1.0 / (last - first);
            let from = first - start;
            let begin = 0.5 * slant * (1.0 - from) * (1.0 - from);
            let to = last - end + 1.0;
            let rest = 0.5 * slant * to * to;
            covered[line + index] += area * begin;
            if end == start + 2.0 {
                covered[line + index + 1] += area * (1.0 - begin - rest);
            } else {
                let second = slant * (1.5 - from);
                covered[line + index + 1] += area * (second - begin);
                for middle in index + 2..end as usize - 1 {
                    covered[line + middle] += area * slant;
                }
                let before = second + (end - start - 3.0) * slant;
                covered[line + end as usize - 1] += area * (1.0 - before - rest);
            }
            covered[line + end as usize] += area * rest;
        }
        x = next;
    }
}

/// The color of an image at a point, multiplied with its alpha. The point is in pixels of the image from its lower left
/// corner. If the image is drawn smaller, the pixels which fall together are mixed.
pub fn sample(image: &Image, point: Vec2, footprint: Vec2) -> Vec4 {
    let steps = footprint.ceil().clamp(Vec2::ONE, Vec2::splat(8.0));
    let mut sum = Vec4::ZERO;
    for row in 0..steps.y as usize {
        for column in 0..steps.x as usize {
            let place = (vec2(column as f32, row as f32) + 0.5) / steps - 0.5;
            sum += mixed(image, point + place * if steps == Vec2::ONE { Vec2::ZERO } else { footprint });
        }
    }
    sum / (steps.x * steps.y)
}

/// The color of an image of which the pixels stay visible. They are only mixed at their borders, or if the image gets smaller.
pub fn nearest(image: &Image, point: Vec2, footprint: Vec2) -> Vec4 {
    if footprint.max_element() >= 1.0 {
        return sample(image, point, footprint);
    }
    let edge = (point - 0.5).floor() + 1.0;
    let part = ((point - edge) / footprint.max(Vec2::splat(1e-3))).clamp(Vec2::splat(-0.5), Vec2::splat(0.5));
    mixed(image, edge + part)
}

/// Mixes the four pixels around a point.
fn mixed(image: &Image, point: Vec2) -> Vec4 {
    let place = vec2(point.x, image.height as f32 - point.y) - 0.5;
    let (whole, part) = (place.floor(), place - place.floor());
    let pixel = |x: f32, y: f32| {
        let x = (whole.x + x).clamp(0.0, image.width as f32 - 1.0) as usize;
        let y = (whole.y + y).clamp(0.0, image.height as f32 - 1.0) as usize;
        let at = (y * image.width + x) * 4;
        let color = Vec4::from_array(std::array::from_fn(|c| f32::from(image.pixels[at + c]) / 255.0));
        (color.truncate() * color.w).extend(color.w)
    };
    let upper = pixel(0.0, 0.0).lerp(pixel(1.0, 0.0), part.x);
    let lower = pixel(0.0, 1.0).lerp(pixel(1.0, 1.0), part.x);
    upper.lerp(lower, part.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(canvas: &Canvas, x: usize, y: usize) -> f32 {
        canvas.pixels[y * canvas.width + x].w
    }

    #[test]
    fn shapes_cover_their_inside() {
        let mut canvas = Canvas::new(8, 8);
        // A square from 1.5 to 5.5
        let corners = [vec2(1.5, 1.5), vec2(5.5, 1.5), vec2(5.5, 5.5), vec2(1.5, 5.5)];
        let lines: Vec<_> = (0..4).map(|i| (corners[i], corners[(i + 1) % 4])).collect();
        canvas.shape(&lines, &canvas.whole(), |_| Vec4::ONE);
        for ((x, y), wanted) in [((3, 3), 1.0), ((1, 3), 0.5), ((5, 3), 0.5), ((1, 1), 0.25), ((6, 3), 0.0), ((0, 0), 0.0)] {
            assert!((alpha(&canvas, x, y) - wanted).abs() < 0.01, "{x} {y}: {}", alpha(&canvas, x, y));
        }
        // The area of a triangle with a slanted side
        let mut canvas = Canvas::new(16, 16);
        let corners = [vec2(1.0, 1.0), vec2(14.0, 3.0), vec2(4.0, 13.0)];
        let lines: Vec<_> = (0..3).map(|i| (corners[i], corners[(i + 1) % 3])).collect();
        canvas.shape(&lines, &canvas.whole(), |_| Vec4::ONE);
        let area: f32 = canvas.pixels.iter().map(|p| p.w).sum();
        assert!((area - 75.0).abs() < 0.1, "{area}");
    }

    #[test]
    fn rectangles_can_be_turned_and_clipped() {
        let mut canvas = Canvas::new(10, 10);
        let matrix = Affine2::from_angle_translation(std::f32::consts::FRAC_PI_2, vec2(5.0, 5.0));
        let rect = Rect { min: vec2(-1.0, -3.0), max: vec2(1.0, 3.0) };
        let clip = canvas.whole().within(vec2(0.0, 0.0), vec2(6.0, 10.0));
        canvas.rectangle(matrix, rect, &clip, |_| Vec4::ONE);
        assert!(alpha(&canvas, 3, 5) > 0.99);
        assert!(alpha(&canvas, 5, 2) < 0.01, "it lies on its side now");
        assert!(alpha(&canvas, 7, 5) < 0.01, "this part is not visible");
    }
}
