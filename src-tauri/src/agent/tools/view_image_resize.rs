//! 对齐 image 0.25.10 的 Triangle。只暂存当前行的垂直采样值，随后直接横向采样。
//! 权重、采样次序和最终取整由下方逐像素对照测试约束，升级 image 时一起核对。

use image::{imageops::FilterType, DynamicImage, GenericImageView, ImageBuffer, Pixel};

pub(super) fn fit(image: &DynamicImage, edge: u32) -> DynamicImage {
    let (width, height) = image.dimensions();
    let scale = f64::from(edge) / f64::from(width.max(height));
    let scaled = |size: u32| ((f64::from(size) * scale).round() as u32).max(1);
    let (w, h) = (scaled(width), scaled(height));
    match image {
        DynamicImage::ImageRgb8(src) => DynamicImage::ImageRgb8(resize::<3, _>(src, w, h)),
        DynamicImage::ImageRgba8(src) => DynamicImage::ImageRgba8(resize::<4, _>(src, w, h)),
        _ => image.resize(edge, edge, FilterType::Triangle),
    }
}

/// 一个目标像素在单轴上覆盖的原图范围，以及裁掉边界外样本后归一化的权重。
struct Window {
    start: usize,
    weights: Vec<f32>,
}

impl Window {
    fn new(src: usize, dst: usize, index: usize) -> Self {
        let ratio = src as f32 / dst as f32;
        let radius = ratio.max(1.0);
        let center = (index as f32 + 0.5) * ratio;
        let start = ((center - radius).floor() as usize).min(src - 1);
        let end = ((center + radius).ceil() as usize).clamp(start + 1, src);
        let mut weights = Vec::with_capacity(end - start);
        let mut sum = 0.0;
        for i in start..end {
            let distance = ((i as f32 - (center - 0.5)) / radius).abs();
            let weight = (1.0 - distance).max(0.0);
            weights.push(weight);
            sum += weight;
        }
        for weight in &mut weights {
            *weight /= sum;
        }
        Self { start, weights }
    }
}

fn resize<const C: usize, P: Pixel<Subpixel = u8> + 'static>(
    src: &ImageBuffer<P, Vec<u8>>,
    width: u32,
    height: u32,
) -> ImageBuffer<P, Vec<u8>> {
    let mut out = src.buffer_with_dimensions(width, height);
    let (w, h) = (width as usize, height as usize);
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    // 像素总数受限，但极宽的单行图仍可能有几千万列。按约 8192 个源像素分带，
    // 两侧多取滤波需要的邻居。坐标始终相对整幅图，接缝处的权重完全相同。
    let strip = (8192 * w / sw).max(1);
    for left in (0..w).step_by(strip) {
        let right = (left + strip).min(w);
        let columns: Vec<_> = (left..right).map(|x| Window::new(sw, w, x)).collect();
        let start = columns[0].start;
        let last = &columns[columns.len() - 1];
        let end = last.start + last.weights.len();
        let mut row = vec![0.0_f32; (end - start) * C];
        for (y, dst) in out.chunks_exact_mut(w * C).enumerate() {
            row.fill(0.0);
            let rows = Window::new(sh, h, y);
            for (i, weight) in rows.weights.iter().enumerate() {
                let offset = ((rows.start + i) * sw + start) * C;
                let samples = &src.as_raw()[offset..offset + row.len()];
                for (acc, &value) in row.iter_mut().zip(samples) {
                    *acc += f32::from(value) * weight;
                }
            }
            let (pixels, _) = row.as_chunks::<C>();
            for (pixel, column) in dst[left * C..right * C].chunks_exact_mut(C).zip(&columns) {
                let mut sums = [0.0_f32; C];
                let samples = &pixels[column.start - start..];
                for (sample, weight) in samples.iter().zip(&column.weights) {
                    for c in 0..C {
                        sums[c] += sample[c] * weight;
                    }
                }
                for c in 0..C {
                    pixel[c] = sums[c].clamp(0.0, 255.0).round() as u8;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn pattern(width: u32, height: u32) -> DynamicImage {
        // 高频色块、细笔画、完全透明和半透明区域混排，透明像素下也有颜色。
        let mut state = 42_u32;
        DynamicImage::ImageRgba8(RgbaImage::from_fn(width, height, |x, y| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let [r, g, b, a] = state.to_be_bytes();
            match (x % 13, y % 17) {
                (2 | 9, 3..=13) | (2..=9, 8) => Rgba([0, 0, 0, 255]),
                (1..=10, 2..=14) => Rgba([255; 4]),
                (0, _) => Rgba([r, g, b, 0]),
                _ => Rgba([r, g, b, a]),
            }
        }))
    }

    fn check(image: &DynamicImage, edge: u32) {
        let reference = image.resize(edge, edge, FilterType::Triangle);
        let actual = fit(image, edge);
        assert_eq!(actual.dimensions(), reference.dimensions());
        assert_eq!(actual.color(), reference.color());
        assert_eq!(actual.color_space(), reference.color_space());
        if let Some(index) = actual
            .as_bytes()
            .iter()
            .zip(reference.as_bytes())
            .position(|(a, b)| a != b)
        {
            panic!(
                "{:?} {:?} → {edge}，字节 {index} 不一致，实际 {}，期望 {}",
                image.color(),
                image.dimensions(),
                actual.as_bytes()[index],
                reference.as_bytes()[index]
            );
        }
    }

    #[test]
    fn triangle_matches_every_rgb_and_rgba_channel() {
        for (w, h, edge) in [
            (2, 2, 1),
            (321, 123, 141),
            (123, 321, 141),
            (128, 128, 96),
            (2049, 85, 2048),
            (4096, 37, 2048),
            (8193, 29, 997),
            (32345, 113, 2048),
            (1, 131071, 2048),
            (131071, 1, 2048),
        ] {
            let source = pattern(w, h);
            check(&source, edge);
            check(&DynamicImage::ImageRgb8(source.into_rgb8()), edge);
        }
    }

    #[test]
    fn repeated_snapshot_shrinks_keep_the_same_pixels() {
        let mut actual = pattern(641, 499);
        let mut reference = actual.clone();
        for edge in [451, 338, 253, 189] {
            actual = fit(&actual, edge);
            reference = reference.resize(edge, edge, FilterType::Triangle);
            assert_eq!(actual, reference);
        }
        check(&DynamicImage::ImageRgba16(actual.into_rgba16()), 65);
    }
}
