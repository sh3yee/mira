//! 生成性能验收用的合成大图（20MP / 50MP）。
//!
//! 仓库里不提交几十 MB 的测试图，bench 脚本发现缺图时会调用：
//! `cargo run -p mira-core --release --example gen_bench_images -- target/bench`

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::{ExtendedColorType, RgbImage};

fn main() {
    let dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("target/bench"));
    // 每张图单独一个目录：避免触发前后张预加载，内存线才有可比性。
    let dir20 = dir.join("20mp");
    let dir50 = dir.join("50mp");
    std::fs::create_dir_all(&dir20).expect("create bench dir");
    std::fs::create_dir_all(&dir50).expect("create bench dir");

    write_jpeg(&dir20.join("20mp.jpg"), 5472, 3648);
    write_jpeg(&dir50.join("50mp.jpg"), 8000, 6250);
}

fn write_jpeg(path: &Path, width: u32, height: u32) {
    let mut image = RgbImage::new(width, height);

    // 低频渐变 + 高频细噪点：既像照片一样有细节，又能被 JPEG 正常压缩。
    let sx: Vec<f32> = (0..width)
        .map(|x| (x as f32 * 0.0021).sin() * 0.7 + (x as f32 * 0.0007).cos() * 0.3)
        .collect();
    let sy: Vec<f32> = (0..height)
        .map(|y| (y as f32 * 0.0017).cos() * 0.6 + (y as f32 * 0.0005).sin() * 0.4)
        .collect();

    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let noise = ((seed >> 40) & 0x3f) as f32 - 32.0;
        let base = sx[x as usize] + sy[y as usize] * 0.5;
        let r = (128.0 + 55.0 * base + noise).clamp(0.0, 255.0) as u8;
        let g = (120.0 + 45.0 * (base * 1.3).sin() + noise * 0.8).clamp(0.0, 255.0) as u8;
        let b = (140.0 + 40.0 * (base * 0.7).cos() + noise * 1.2).clamp(0.0, 255.0) as u8;
        *pixel = image::Rgb([r, g, b]);
    }

    let file = File::create(path).expect("create fixture");
    let mut writer = BufWriter::new(file);
    JpegEncoder::new_with_quality(&mut writer, 86)
        .encode(&image, width, height, ExtendedColorType::Rgb8)
        .expect("encode jpeg");

    let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    println!(
        "{}: {}×{} ({:.1} MP, {:.1} MB)",
        path.display(),
        width,
        height,
        width as f64 * height as f64 / 1_000_000.0,
        bytes as f64 / 1_048_576.0
    );
}
