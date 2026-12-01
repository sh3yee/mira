//! 无边框窗口的窗口级交互：拖动与缩放。
//!
//! GPUI 0.2.2 在 Windows 上把 `window_control_area(Drag)` 的命中结果交给了上一帧的
//! 鼠标位置，首次按下时经常拿不到 `HTCAPTION`；`start_window_move` 在 Windows 上
//! 也没有实现。这里直接用 Win32 的 `WM_NCLBUTTONDOWN` 走系统原生的移动/缩放回路，
//! 既保留无边框外观，又拿到系统的吸附、双击最大化和边缘缩放行为。

/// 边缘缩放的命中宽度。
pub const EDGE: f32 = 10.0;
/// 右下角缩放手柄的尺寸。
pub const CORNER: f32 = 16.0;

/// 窗口缩放边。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Edge {
    #[cfg(target_os = "windows")]
    fn hit(self) -> u32 {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
        };
        match self {
            Self::Top => HTTOP,
            Self::Bottom => HTBOTTOM,
            Self::Left => HTLEFT,
            Self::Right => HTRIGHT,
            Self::TopLeft => HTTOPLEFT,
            Self::TopRight => HTTOPRIGHT,
            Self::BottomLeft => HTBOTTOMLEFT,
            Self::BottomRight => HTBOTTOMRIGHT,
        }
    }
}

/// 根据窗口内坐标判断落在哪条缩放边/角上。
pub fn edge_at(x: f32, y: f32, width: f32, height: f32) -> Option<Edge> {
    let left = x <= CORNER;
    let right = x >= width - CORNER;
    let top = y <= CORNER;
    let bottom = y >= height - CORNER;

    if top && left {
        return Some(Edge::TopLeft);
    }
    if top && right {
        return Some(Edge::TopRight);
    }
    if bottom && left {
        return Some(Edge::BottomLeft);
    }
    if bottom && right {
        return Some(Edge::BottomRight);
    }
    if y <= EDGE {
        return Some(Edge::Top);
    }
    if y >= height - EDGE {
        return Some(Edge::Bottom);
    }
    if x <= EDGE {
        return Some(Edge::Left);
    }
    if x >= width - EDGE {
        return Some(Edge::Right);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{Edge, edge_at};

    #[test]
    fn corners_win_over_edges() {
        assert_eq!(edge_at(0.0, 0.0, 100.0, 100.0), Some(Edge::TopLeft));
        assert_eq!(edge_at(100.0, 0.0, 100.0, 100.0), Some(Edge::TopRight));
        assert_eq!(edge_at(0.0, 100.0, 100.0, 100.0), Some(Edge::BottomLeft));
        assert_eq!(edge_at(100.0, 100.0, 100.0, 100.0), Some(Edge::BottomRight));
    }

    #[test]
    fn edges_and_center() {
        assert_eq!(edge_at(50.0, 0.0, 100.0, 100.0), Some(Edge::Top));
        assert_eq!(edge_at(50.0, 100.0, 100.0, 100.0), Some(Edge::Bottom));
        assert_eq!(edge_at(0.0, 50.0, 100.0, 100.0), Some(Edge::Left));
        assert_eq!(edge_at(100.0, 50.0, 100.0, 100.0), Some(Edge::Right));
        assert_eq!(edge_at(50.0, 50.0, 100.0, 100.0), None);
    }
}

/// 开始拖动窗口。调用后由系统接管鼠标，直到松开。
pub fn begin_drag(window: &gpui::Window) {
    #[cfg(target_os = "windows")]
    unsafe {
        send(window, 0x0002); // HTCAPTION
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// 最小化窗口。
pub fn minimize(window: &gpui::Window) {
    #[cfg(target_os = "windows")]
    unsafe {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindow};

        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        ShowWindow(win32.hwnd.get() as _, SW_MINIMIZE);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// 让 Win11 给无边框窗口圆角；旧系统上失败就保持直角。
pub fn round_corners(window: &gpui::Window) {
    #[cfg(target_os = "windows")]
    unsafe {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Graphics::Dwm::{
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
        };

        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let preference: u32 = DWMWCP_ROUND as u32;
        let _ = DwmSetWindowAttribute(
            win32.hwnd.get() as _,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &preference as *const _ as _,
            std::mem::size_of::<u32>() as u32,
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// 切换最大化/还原。GPUI 的 `zoom_window` 只会最大化，不能还原。
pub fn toggle_maximize(window: &gpui::Window) {
    #[cfg(target_os = "windows")]
    unsafe {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::UI::WindowsAndMessaging::{SW_MAXIMIZE, SW_RESTORE, ShowWindow};

        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let command = if window.is_maximized() {
            SW_RESTORE
        } else {
            SW_MAXIMIZE
        };
        ShowWindow(win32.hwnd.get() as _, command);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// 开始从指定边缩放窗口。调用后由系统接管鼠标，直到松开。
pub fn begin_resize(window: &gpui::Window, edge: Edge) {
    #[cfg(target_os = "windows")]
    unsafe {
        send(window, edge.hit());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, edge);
    }
}

#[cfg(target_os = "windows")]
unsafe fn send(window: &gpui::Window, hit: u32) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SendMessageW, WM_NCLBUTTONDOWN,
    };

    if std::env::var_os("MIRA_DEBUG").is_some() {
        eprintln!("chrome send hit={hit}");
    }

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };

    let mut point = POINT { x: 0, y: 0 };
    // 多屏坐标可能为负，按 MAKELPARAM 的低/高 16 位打包。
    let cursor = unsafe {
        if GetCursorPos(&mut point) != 0 {
            ((point.y as isize & 0xffff) << 16) | (point.x as isize & 0xffff)
        } else {
            0
        }
    };

    // 系统在收到 WM_NCLBUTTONDOWN 后进入自己的移动/缩放消息循环，必须释放 GPUI 的捕获。
    unsafe {
        ReleaseCapture();
        SendMessageW(
            win32.hwnd.get() as _,
            WM_NCLBUTTONDOWN,
            hit as usize,
            cursor,
        );
    }
    if std::env::var_os("MIRA_DEBUG").is_some() {
        eprintln!("chrome send done hit={hit}");
    }
}
