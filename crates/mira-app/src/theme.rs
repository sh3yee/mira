//! 配色：默认 WPS 式浅色，可用 `MIRA_THEME=dark|system` 覆盖。
//!
//! 看图器的画面主体是照片本身，外围 chrome 越安静越好；WPS 看图为白底，
//! 所以默认不跟随系统深色，避免深色系统下一打开就变成另一套观感。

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
    bg: 0x17181B,
    text: 0xE8EAED,
    muted: 0x9AA0A6,
    faint: 0x7A8087,
    accent: 0x5B8DFF,
    panel: 0x1F2125,
    panel_border: 0x34373D,
    error_text: 0xFF7B72,
    toast_bg: 0x2B1D1D,
    toast_border: 0x5A2E2E,
    toast_text: 0xFF9A90,
    dark: true,
};

pub const LIGHT: Palette = Palette {
    // WPS 看图基线：灰壳 + 白色浮层 + #2B6CFF 主色。
    bg: 0xF2F4F5,
    text: 0x1F2329,
    muted: 0x646A73,
    faint: 0x8F959E,
    accent: 0x2B6CFF,
    panel: 0xFFFFFF,
    panel_border: 0xE5E7EB,
    error_text: 0xC0392B,
    toast_bg: 0xFDECEC,
    toast_border: 0xF0B8B8,
    toast_text: 0xA32828,
    dark: false,
};

impl Palette {
    pub fn for_window(appearance: WindowAppearance) -> Self {
        match std::env::var("MIRA_THEME").as_deref() {
            Ok("light") => return LIGHT,
            Ok("dark") => return DARK,
            Ok("system") => {}
            _ => return LIGHT,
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
}
