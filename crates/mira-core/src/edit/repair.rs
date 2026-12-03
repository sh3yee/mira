use image::{Rgba, RgbaImage};

use super::{CropRect, MAX_MOSAIC_RADIUS, brush_spans};
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepairRegion {
    Brush {
        points: Vec<(u32, u32)>,
        radius: u32,
    },
    Rectangle(CropRect),
    Ellipse(CropRect),
}

/// Fill the selection by interpolating surrounding pixels along rows and columns.
pub(super) fn apply(image: &RgbaImage, region: &RepairRegion) -> Result<RgbaImage> {
    let dimensions = image.dimensions();
    let rect = match region {
        RepairRegion::Rectangle(rect) | RepairRegion::Ellipse(rect) if rect.fits(dimensions) => {
            *rect
        }
        RepairRegion::Brush { points, radius }
            if !points.is_empty()
                && (1..=MAX_MOSAIC_RADIUS).contains(radius)
                && points
                    .iter()
                    .all(|&(x, y)| x < dimensions.0 && y < dimensions.1) =>
        {
            let (mut left, mut top) = points[0];
            let (mut right, mut bottom) = (left, top);
            for &(x, y) in points {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
            left = left.saturating_sub(*radius);
            top = top.saturating_sub(*radius);
            right = right.saturating_add(*radius).min(dimensions.0 - 1);
            bottom = bottom.saturating_add(*radius).min(dimensions.1 - 1);
            CropRect {
                x: left,
                y: top,
                width: right - left + 1,
                height: bottom - top + 1,
            }
        }
        _ => return Err(Error::Edit("修补范围超出图像或为空".to_owned())),
    };
    let width = rect.width as usize;
    let height = rect.height as usize;
    let mut mask = vec![false; width * height];
    match region {
        RepairRegion::Rectangle(_) => mask.fill(true),
        RepairRegion::Ellipse(_) => {
            let (rx, ry) = (width as f32 / 2.0, height as f32 / 2.0);
            for y in 0..height {
                for x in 0..width {
                    mask[y * width + x] = ((x as f32 + 0.5) / rx - 1.0).powi(2)
                        + ((y as f32 + 0.5) / ry - 1.0).powi(2)
                        <= 1.0;
                }
            }
        }
        RepairRegion::Brush { points, radius } => {
            brush_spans(dimensions, points, *radius, |y, l, r| {
                let offset = (y - rect.y) as usize * width;
                mask[offset + (l - rect.x) as usize..=offset + (r - rect.x) as usize].fill(true);
            })
        }
    }
    let mut out = image.clone();
    let mut horizontal = vec![false; height];
    for axis in [0, 1] {
        let (line_count, length) = if axis == 0 {
            (height, width)
        } else {
            (width, height)
        };
        for line in 0..line_count {
            let at = |pos| {
                if axis == 0 {
                    line * width + pos
                } else {
                    pos * width + line
                }
            };
            let point = |pos: i64| {
                if axis == 0 {
                    (i64::from(rect.x) + pos, i64::from(rect.y) + line as i64)
                } else {
                    (i64::from(rect.x) + line as i64, i64::from(rect.y) + pos)
                }
            };
            let get = |pos| {
                let (x, y) = point(pos);
                (x >= 0 && y >= 0 && x < i64::from(dimensions.0) && y < i64::from(dimensions.1))
                    .then(|| *image.get_pixel(x as u32, y as u32))
            };
            let mut pos = 0;
            while pos < length {
                if !mask[at(pos)] {
                    pos += 1;
                    continue;
                }
                let start = pos;
                while pos < length && mask[at(pos)] {
                    pos += 1;
                }
                let end = pos;
                let (left, right) = match (get(start as i64 - 1), get(end as i64)) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(pixel), None) | (None, Some(pixel)) => (pixel, pixel),
                    _ => continue,
                };
                if axis == 0 {
                    horizontal[line] = true;
                }
                for index in start..end {
                    let t = (index - start + 1) as u32;
                    let span = (end - start + 1) as u32;
                    let (x, y) = point(index as i64);
                    let pixel = out.get_pixel_mut(x as u32, y as u32);
                    let mut color = pixel.0;
                    for channel in 0..3 {
                        let sample = (u64::from(left[channel]) * u64::from(span - t)
                            + u64::from(right[channel]) * u64::from(t))
                            / u64::from(span);
                        color[channel] = if axis == 1 && horizontal[index] {
                            (u16::from(color[channel]) + sample as u16).div_ceil(2) as u8
                        } else {
                            sample as u8
                        };
                    }
                    *pixel = Rgba(color);
                }
            }
        }
    }
    if &out == image
        && mask.iter().all(|covered| *covered)
        && rect.width == dimensions.0
        && rect.height == dimensions.1
    {
        return Err(Error::Edit("请缩小修补范围，为修补保留周围像素".to_owned()));
    }
    Ok(out)
}
