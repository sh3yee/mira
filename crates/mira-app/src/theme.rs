//! 配色：跟随 Windows 的亮/暗外观。
//!
//! 看图器的画面主体是照片本身，外围的窗口底色、文件名、索引线、重命名面板
//! 都要跟着系统走，否则亮色系统下会突然出现一块深色板。

use gpui::{Hsla, WindowAppearance, black, white};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    /// 窗口底色（照片周围的留白）
    pub bg: u32,
    /// 主要文字（重命名输入、正文）
    pub text: u32,
    /// 次要文字（载入中、重命名提示）
    pub muted: u32,
    /// 更淡的文字（左下角文件名）
    pub faint: u32,
    /// 索引条当前项
    pub accent: u32,
    pub panel: u32,
    pub panel_border: u32,
    pub error_text: u32,
    pub toast_bg: u32,
    pub toast_border: u32,
    pub toast_text: u32,
    /// 深色主题下索引线用白色，浅色下用黑色
    pub dark: bool,
}

pub const DARK: Palette = Palette {
    bg: 0x141414,
    text: 0xE8E8E8,
    muted: 0x8A8A8A,
    faint: 0x6E6E6E,
    accent: 0x7CB2FF,
    panel: 0x1E1E1E,
    panel_border: 0x3A3A3A,
    error_text: 0xFF6B6B,
    toast_bg: 0x2A1515,
    toast_border: 0x5A2A2A,
    toast_text: 0xFF8A8A,
    dark: true,
};

pub const LIGHT: Palette = Palette {
    bg: 0xF4F4F6,
    text: 0x1C1C1E,
    muted: 0x6B6B70,
    faint: 0x8A8A8E,
    accent: 0x2F6FE0,
    panel: 0xFFFFFF,
    panel_border: 0xD9D9DE,
    error_text: 0xC93B3B,
    toast_bg: 0xFDECEC,
    toast_border: 0xF0B8B8,
    toast_text: 0xB03030,
    dark: false,
};

impl Palette {
    pub fn for_window(appearance: WindowAppearance) -> Self {
        // 内部调试用：MIRA_THEME=light|dark 可强制配色，方便截图核对
        match std::env::var("MIRA_THEME").as_deref() {
            Ok("light") => return LIGHT,
            Ok("dark") => return DARK,
            _ => {}
        }
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => DARK,
            WindowAppearance::Light | WindowAppearance::VibrantLight => LIGHT,
        }
    }

    /// 索引条里非当前项的细线
    pub fn tick(&self) -> Hsla {
        if self.dark {
            white().opacity(0.62)
        } else {
            black().opacity(0.55)
        }
    }

    pub fn tick_hover(&self) -> Hsla {
        if self.dark {
            white()
        } else {
            black().opacity(0.85)
        }
    }
}
