//! 生成测试用大图（渐变 + 棋盘格，方便目测缩放清晰度）
//! 用法：cargo run --release --bin gen -- testdata/p50.jpg 8000 6000

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args
        .first()
        .cloned()
        .unwrap_or_else(|| "testdata/photo.jpg".to_string());
    let w: u32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(4000);
    let h: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3000);

    if let Some(dir) = Path::new(&path).parent() {
        std::fs::create_dir_all(dir).ok();
    }

    let mut img = image::RgbImage::new(w, h);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let checker = ((x / 128) + (y / 128)) % 2 == 0;
        let r = (x * 255 / w.max(1)) as u8;
        let g = (y * 255 / h.max(1)) as u8;
        let b = if checker { 210 } else { 32 };
        *p = image::Rgb([r, g, b]);
    }

    let mut file = std::fs::File::create(&path).expect("create file");
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 92);
    enc.encode_image(&image::DynamicImage::ImageRgb8(img))
        .expect("encode");
    println!("wrote {path} {w}x{h} ({:.1} MP)", (w as f64 * h as f64) / 1e6);
}
