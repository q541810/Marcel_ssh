//! 对齐 image 0.25.10 的 Triangle。只暂存当前行的垂直采样值，随后直接横向采样。
//! 权重、采样次序和最终取整由下方逐像素对照测试约束，升级 image 时一起核对。

use image::{imageops::FilterType, DynamicImage, GenericImageView, ImageBuffer, Pixel, Primitive};

pub(super) fn fit(image: &DynamicImage, edge: u32) -> DynamicImage {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 || edge == 0 || edge >= width.max(height) {
        return image.resize(edge, edge, FilterType::Triangle);
    }
    let scale = f64::from(edge) / f64::from(width.max(height));
    let scaled = |size: u32| ((f64::from(size) * scale).round() as u32).max(1);
    let (w, h) = (scaled(width), scaled(height));
    match image {
        DynamicImage::ImageLuma8(src) => DynamicImage::ImageLuma8(resize::<1, _>(src, w, h)),
        DynamicImage::ImageLumaA8(src) => DynamicImage::ImageLumaA8(resize::<2, _>(src, w, h)),
        DynamicImage::ImageRgb8(src) => DynamicImage::ImageRgb8(resize::<3, _>(src, w, h)),
        DynamicImage::ImageRgba8(src) => DynamicImage::ImageRgba8(resize::<4, _>(src, w, h)),
        DynamicImage::ImageLuma16(src) => DynamicImage::ImageLuma16(resize::<1, _>(src, w, h)),
        DynamicImage::ImageLumaA16(src) => DynamicImage::ImageLumaA16(resize::<2, _>(src, w, h)),
        DynamicImage::ImageRgb16(src) => DynamicImage::ImageRgb16(resize::<3, _>(src, w, h)),
        DynamicImage::ImageRgba16(src) => DynamicImage::ImageRgba16(resize::<4, _>(src, w, h)),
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

// 对齐 image 的 FloatNearest，两个方向都采样完成后才按原通道位深取整。
fn nearest<T: Primitive + Into<f32>>(value: f32) -> T {
    let value = value.clamp(T::DEFAULT_MIN_VALUE.into(), T::DEFAULT_MAX_VALUE.into());
    T::from(value.round()).expect("clamped integer channel")
}

fn resize<const C: usize, P: Pixel + 'static>(
    src: &ImageBuffer<P, Vec<P::Subpixel>>,
    width: u32,
    height: u32,
) -> ImageBuffer<P, Vec<P::Subpixel>>
where
    P::Subpixel: Into<f32>,
{
    debug_assert_eq!(C, usize::from(P::CHANNEL_COUNT));
    let mut out = src.buffer_with_dimensions(width, height);
    let (w, h) = (width as usize, height as usize);
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    // 像素总数受限，但极宽的单行图仍可能有几千万列。按约 8192 个源像素分带，
    // 两侧多取滤波需要的邻居。坐标始终相对整幅图，接缝处的权重完全相同。
    let strip = (8192 * u64::from(width) / u64::from(src.width())).max(1) as usize;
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
                    *acc += value.into() * weight;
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
                    pixel[c] = nearest(sums[c]);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Luma, LumaA, Rgb, Rgba, RgbaImage};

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
        assert_eq!(actual.as_bytes().len(), reference.as_bytes().len());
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
    fn triangle_preserves_grayscale_alpha_and_full_16_bit_precision() {
        for (w, h, edge) in [
            (2, 1, 1),
            (1, 2, 1),
            (51, 77, 39),
            (2049, 5, 2048),
            (8301, 9, 1011),
            (1, 65537, 2048),
            (65537, 1, 2048),
        ] {
            // 高低字节分别变化，透明处保留颜色，覆盖半值取整、通道上下界和分带接缝。
            let samples = |x: u32, y: u32| {
                let i = x + y * w;
                let v = i.wrapping_mul(40503) as u16;
                let a = [0, 1, 255, 256, 32768, 65534, 65535][i as usize % 7];
                [v, a, !v, !a]
            };
            let gray = ImageBuffer::from_fn(w, h, |x, y| Luma([samples(x, y)[0]]));
            let gray_alpha = ImageBuffer::from_fn(w, h, |x, y| {
                let [v, a, ..] = samples(x, y);
                LumaA([v, a])
            });
            let rgb = ImageBuffer::from_fn(w, h, |x, y| {
                let [r, g, b, _] = samples(x, y);
                Rgb([r, g, b])
            });
            let rgba = ImageBuffer::from_fn(w, h, |x, y| Rgba(samples(x, y)));
            let gray = DynamicImage::ImageLuma16(gray);
            let gray_alpha = DynamicImage::ImageLumaA16(gray_alpha);
            check(&gray, edge);
            check(&gray_alpha, edge);
            check(&DynamicImage::ImageLuma8(gray.into_luma8()), edge);
            check(
                &DynamicImage::ImageLumaA8(gray_alpha.into_luma_alpha8()),
                edge,
            );
            check(&DynamicImage::ImageRgb16(rgb), edge);
            check(&DynamicImage::ImageRgba16(rgba), edge);
        }
    }

    #[test]
    fn non_integer_formats_and_non_shrinks_use_image_behavior() {
        check(&DynamicImage::new_luma8(0, 7), 5);
        check(&DynamicImage::new_luma16(8, 0), 5);
        check(&pattern(9, 7), 0);
        check(&pattern(9, 7), 9);
        check(&pattern(9, 7), 13);
        check(
            &DynamicImage::ImageRgba32F(pattern(13, 7).into_rgba32f()),
            5,
        );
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
