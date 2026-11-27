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
