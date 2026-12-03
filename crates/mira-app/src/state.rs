//! 窗口位置/大小记忆。
//!
//! 存成一行纯文本：`x y w h maximized`，位置在 `%LOCALAPPDATA%\Mira\window.txt`。
//! 不用 JSON / 序列化库：只有五个数字，读写都不值得引依赖。

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Memory {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub maximized: bool,
}

fn dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Mira")
}

fn file() -> PathBuf {
    dir().join("window.txt")
}

impl Memory {
    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(file()).ok()?;
        let mut parts = text.split_whitespace();
        let x = parts.next()?.parse().ok()?;
        let y = parts.next()?.parse().ok()?;
        let w = parts.next()?.parse().ok()?;
        let h = parts.next()?.parse().ok()?;
        let maximized = parts.next() == Some("1");
        if w < 240.0 || h < 180.0 {
            return None;
        }
        Some(Self { x, y, w, h, maximized })
    }

    pub fn save(&self) {
        let _ = std::fs::create_dir_all(dir());
        let text = format!(
            "{:.0} {:.0} {:.0} {:.0} {}",
            self.x,
            self.y,
            self.w,
            self.h,
            if self.maximized { 1 } else { 0 }
        );
        let _ = std::fs::write(file(), text);
    }
}

#[derive(Clone)]
pub(crate) struct FavoriteWatermark {
    pub text: String,
    pub font: String,
    pub size: u32,
    pub opacity: u32,
    pub angle: i16,
    pub spacing: u32,
    pub color: [u8; 4],
    pub tile: bool,
    pub bold: bool,
}

impl FavoriteWatermark {
    pub fn load() -> Option<Self> {
        let content = std::fs::read_to_string(dir().join("watermark.txt")).ok()?;
        let (settings, text) = content.split_once('\n')?;
        let (font, settings) = settings.split_once('\t')?;
        let mut fields = settings.split_whitespace();
        let size: u32 = fields.next()?.parse().ok()?;
        let opacity: u32 = fields.next()?.parse().ok()?;
        let angle: i16 = fields.next()?.parse().ok()?;
        let spacing: u32 = fields.next()?.parse().ok()?;
        let color = u32::from_str_radix(fields.next()?, 16).ok()?.to_be_bytes();
        let tile = fields.next()? == "1";
        let bold = fields.next()? == "1";
        if !(1..=4096).contains(&size)
            || opacity > 100
            || !(-180..=180).contains(&angle)
            || !(1..=300).contains(&spacing)
            || text.trim().is_empty()
        {
            return None;
        }
        Some(Self {
            text: text.to_owned(),
            font: font.to_owned(),
            size,
            opacity,
            angle,
            spacing,
            color,
            tile,
            bold,
        })
    }

    pub fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(dir())?;
        let settings = format!(
            "{}\t{} {} {} {} {:08x} {} {}\n{}",
            self.font,
            self.size,
            self.opacity,
            self.angle,
            self.spacing,
            u32::from_be_bytes(self.color),
            u8::from(self.tile),
            u8::from(self.bold),
            self.text
        );
        std::fs::write(dir().join("watermark.txt"), settings)
    }
}
