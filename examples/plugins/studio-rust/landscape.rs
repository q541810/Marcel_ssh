//! 纯程序绘制。每像素只存一个调色板索引，山脊和树木用整数线段拼成。

const INK: u8 = 240;
const SUN: u8 = 255;

// 天顶、霞光、地平线、远山、近山、树影、高光。
const NIGHT: [u32; 7] = [
    0x10132e, 0x424894, 0xee9fb4, 0x47487d, 0x252f5d, 0x0b1332, 0xfff8de,
];
const DUSK: [u32; 7] = [
    0x382e6b, 0xd66482, 0xffcd7f, 0xab506b, 0x653561, 0x251d41, 0xfff6bf,
];
const DAWN: [u32; 7] = [
    0x355990, 0xed9a99, 0xffdfad, 0x91718b, 0x42496e, 0x192240, 0xfffbe6,
];
const MIST: [u32; 7] = [
    0x15506c, 0x49b6b2, 0xffeca7, 0x38878e, 0x185267, 0x092837, 0xfffddd,
];

struct Dice(u32);

impl Dice {
    fn next(&mut self, limit: i32) -> i32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.0 >> 8) as i32 % limit
    }
}

fn palette(prompt: &str, dice: &mut Dice) -> Vec<u8> {
    let lower = prompt.to_ascii_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|key| lower.contains(key));
    let [top, sky, glow, far, hill, pine, sun] =
        if has(&["夜", "星", "月", "night", "moon", "star"]) {
            NIGHT
        } else if has(&["落日", "日落", "夕", "暮", "晚", "sunset", "dusk"]) {
            DUSK
        } else if has(&["晨", "日出", "朝", "晓", "sunrise", "dawn"]) {
            DAWN
        } else if has(&["青", "绿", "雾", "mist", "green", "teal"]) {
            MIST
        } else {
            [NIGHT, DUSK, DAWN, MIST][dice.next(4) as usize]
        };

    let mut colors = Vec::with_capacity(256 * 3);
    let mut ramp = |a: u32, b: u32, steps, start, end| {
        for i in 0..steps {
            let t = start + (end - start) * i / (steps - 1);
            for shift in [16, 8, 0] {
                let from = ((a >> shift) & 255_u32) as i32;
                let to = ((b >> shift) & 255_u32) as i32;
                colors.push((from + (to - from) * t / 100) as u8);
            }
        }
    };
    ramp(top, sky, 64, 0, 99);
    ramp(sky, glow, 64, 0, 100);
    ramp(far, glow, 32, 0, 58);
    ramp(hill, far, 32, 0, 63);
    ramp(glow, hill, 32, 20, 100);
    ramp(sky, sun, 16, 10, 100);
    ramp(pine, sun, 16, 0, 100);
    colors
}

pub struct Landscape {
    w: i32,
    h: i32,
    pixels: Vec<u8>,
    colors: Vec<u8>,
    dice: Dice,
}

impl Landscape {
    pub fn new(prompt: &str, size: Option<&str>) -> Self {
        // 只取横竖方向，输入不能控制内存分配量。
        let dimensions = size.and_then(|s| {
            let (w, h) = s.split_once(['x', 'X', '×', ':'])?;
            Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
        });
        let (w, h) = match dimensions {
            Some((w, h)) if w > 0 && w < h => (240, 384),
            Some((w, h)) if w > 0 && w == h => (320, 320),
            _ => (384, 240),
        };
        let seed = prompt
            .bytes()
            .fold(2166136261_u32, |n, b| (n ^ b as u32).wrapping_mul(16777619));
        let mut dice = Dice(seed);
        Self {
            w,
            h,
            pixels: vec![0; (w * h) as usize],
            colors: palette(prompt, &mut dice),
            dice,
        }
    }

    pub fn size(&self) -> String {
        format!("{}×{}", self.w, self.h)
    }

    fn line(&mut self, x0: i32, x1: i32, y: i32, color: u8) {
        if (0..self.h).contains(&y) && x0 < self.w && x1 >= 0 && x0 <= x1 {
            let offset = self.w * y;
            let begin = (offset + x0.max(0)) as usize;
            let end = (offset + x1.min(self.w - 1)) as usize;
            self.pixels[begin..=end].fill(color);
        }
    }

    fn sky(&mut self, horizon: i32, cx: i32) {
        for y in 0..horizon {
            self.line(0, self.w, y, (y * 124 / horizon) as u8);
        }
        for _ in 0..45 {
            let x = self.dice.next(self.w);
            let y = self.dice.next(self.h / 4);
            let light = 247 + self.dice.next(9) as u8;
            if light == SUN {
                self.line(x - 1, x + 1, y, 249);
                self.line(x, x, y - 1, 249);
                self.line(x, x, y + 1, 249);
            }
            self.line(x, x, y, light);
        }
        let cy = self.h * (27 + self.dice.next(8)) / 100;
        let radius = self.w.min(self.h) / 10;
        for r in [3 * radius, 2 * radius, 3 * radius / 2, radius] {
            for dy in -r..=r {
                let dx = (r * r - dy * dy).isqrt();
                let color = if r == radius {
                    SUN
                } else {
                    ((cy + dy) * 124 / horizon + 21 * radius / r).clamp(0, 127) as u8
                };
                self.line(cx - dx, cx + dx, cy + dy, color);
            }
        }
    }

    fn ridge(&mut self, horizon: i32, valley: i32, near: bool) {
        let amplitude = self.h / 12;
        let mut peaks = vec![0; self.w as usize];
        // 叠加不同间距的折线，避免每个像素都计算三角函数。
        for gap in [73, 31, 12, 5, 2] {
            let height = 1 + gap * amplitude / 50;
            let mut from = self.dice.next(height);
            for section in peaks.chunks_mut(gap as usize) {
                let to = self.dice.next(height);
                for (i, peak) in section.iter_mut().enumerate() {
                    *peak += from + (to - from) * i as i32 / gap;
                }
                from = to;
            }
        }
        for (x, noise) in peaks.into_iter().enumerate() {
            let x = x as i32;
            let slope = (x - valley).abs() * self.h / (self.w * 4);
            let rise = if near {
                (noise / 2 + slope - amplitude / 2).max(1)
            } else {
                noise + slope + amplitude / 3
            };
            for dy in 1..=rise {
                let color = if near { 191 } else { 159 } - 31 * dy / rise;
                self.pixels[((horizon - dy) * self.w + x) as usize] = color as u8;
            }
        }
    }

    fn lake(&mut self, horizon: i32, cx: i32) {
        for y in horizon..self.h {
            let depth = y - horizon;
            let color = 192 + (depth * 32 / (self.h - horizon)) as u8;
            self.line(0, self.w, y, color);
            for _ in 0..4 {
                let x = self.dice.next(self.w);
                let width = self.dice.next(18);
                let shadow = (color + 2 - self.dice.next(5) as u8).clamp(192, 223);
                self.line(x, x + width, y, shadow);
            }
            let spread = 6 + depth / 4;
            let x = cx + self.dice.next(2 * spread) - spread;
            let width = 1 + self.dice.next(spread);
            let light = 239 - (depth / 10).min(12) as u8;
            self.line(x - width, x + width, y, light);
        }
    }

    fn shore(&mut self, left: bool) {
        let extent = self.w * (27 + self.dice.next(21)) / 100;
        let rise = self.h / 6;
        for dx in 0..extent {
            let x = if left { dx } else { self.w - 1 - dx };
            let base = self.h - (extent - dx) * rise / extent - self.dice.next(3);
            for y in base..self.h {
                self.pixels[(y * self.w + x) as usize] = INK;
            }
            if self.dice.next(7) != 0 {
                continue;
            }
            let height = 6 + (extent - dx) * self.dice.next(self.h / 3) / extent;
            for i in 0..=height {
                let half = (i / 11 + self.dice.next(2)) * (3 + i % 5) / 5;
                self.line(x - half, x + half, base - height + i, INK);
            }
        }
    }

    pub fn paint(&mut self) {
        let horizon = self.h * 2 / 3;
        let cx = self.w * (30 + self.dice.next(41)) / 100;
        self.sky(horizon, cx);
        self.ridge(horizon, cx, false);
        self.ridge(horizon, self.w - cx, true);
        self.lake(horizon, cx);
        self.shore(true);
        self.shore(false);
    }

    pub fn png(&self) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, self.w as u32, self.h as u32);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(self.colors.as_slice());
        // 数据量约 100 KiB。跳过压缩，节省手机上的解释执行时间。
        encoder.set_compression(png::Compression::NoCompression);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&self.pixels).ok()?;
        writer.finish().ok()?;
        Some(bytes)
    }
}
