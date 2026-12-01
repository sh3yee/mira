//! 缩放/平移的纯数学。坐标系约定：
//! - `scale`  = 屏幕逻辑像素 / 图像像素（1.0 = 1:1）
//! - `offset` = 图像左上角在视口中的位置（逻辑像素）

/// 视图状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub scale: f32,
    pub offset: (f32, f32),
}

/// 最大放大倍数（相对 1:1）。
pub const MAX_ZOOM: f32 = 8.0;

/// 适应窗口的缩放比。小图不放大（最多 1:1），避免模糊。
pub fn fit_scale(image: (f32, f32), viewport: (f32, f32)) -> f32 {
    if image.0 <= 0.0 || image.1 <= 0.0 || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
        return 1.0;
    }
    (viewport.0 / image.0).min(viewport.1 / image.1).min(1.0)
}

/// 以给定缩放居中。
pub fn centered(scale: f32, image: (f32, f32), viewport: (f32, f32)) -> View {
    View {
        scale,
        offset: (
            (viewport.0 - image.0 * scale) / 2.0,
            (viewport.1 - image.1 * scale) / 2.0,
        ),
    }
}

/// 适应窗口并居中。
pub fn fitted(image: (f32, f32), viewport: (f32, f32)) -> View {
    centered(fit_scale(image, viewport), image, viewport)
}

/// 适应窗口时四周留出的呼吸空间。
pub const FIT_PADDING: f32 = 20.0;

/// 适应窗口并居中（带四周留白）。
pub fn fitted_padded(image: (f32, f32), viewport: (f32, f32), padding: f32) -> View {
    let inner = (
        (viewport.0 - padding * 2.0).max(1.0),
        (viewport.1 - padding * 2.0).max(1.0),
    );
    centered(fit_scale(image, inner), image, viewport)
}

/// 钳制平移：图比视口大时边缘不许离开视口，图比视口小时居中。
pub fn clamp(image: (f32, f32), viewport: (f32, f32), view: View) -> View {
    let width = image.0 * view.scale;
    let height = image.1 * view.scale;

    let x = if width <= viewport.0 {
        (viewport.0 - width) / 2.0
    } else {
        view.offset.0.clamp(viewport.0 - width, 0.0)
    };
    let y = if height <= viewport.1 {
        (viewport.1 - height) / 2.0
    } else {
        view.offset.1.clamp(viewport.1 - height, 0.0)
    };

    View { scale: view.scale, offset: (x, y) }
}

/// 以光标为锚点缩放：光标下的图像点保持不动。
pub fn zoom_at(
    image: (f32, f32),
    viewport: (f32, f32),
    view: View,
    cursor: (f32, f32),
    new_scale: f32,
) -> View {
    let min_scale = fit_scale(image, viewport);
    let scale = new_scale.clamp(min_scale, MAX_ZOOM);

    let image_x = (cursor.0 - view.offset.0) / view.scale;
    let image_y = (cursor.1 - view.offset.1) / view.scale;

    clamp(
        image,
        viewport,
        View {
            scale,
            offset: (cursor.0 - image_x * scale, cursor.1 - image_y * scale),
        },
    )
}

/// 平移（delta 为屏幕像素增量）。
pub fn pan(image: (f32, f32), viewport: (f32, f32), view: View, delta: (f32, f32)) -> View {
    clamp(
        image,
        viewport,
        View {
            scale: view.scale,
            offset: (view.offset.0 + delta.0, view.offset.1 + delta.1),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: (f32, f32) = (4000.0, 3000.0);
    const VIEWPORT: (f32, f32) = (1280.0, 800.0);

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    #[test]
    fn fit_never_upscales_small_images() {
        assert_eq!(fit_scale((200.0, 100.0), (1920.0, 1080.0)), 1.0);
    }

    #[test]
    fn fit_uses_the_tighter_axis() {
        let scale = fit_scale(IMAGE, VIEWPORT);
        let expected = (VIEWPORT.0 / IMAGE.0).min(VIEWPORT.1 / IMAGE.1);
        assert!(approx(scale, expected), "{scale} vs {expected}");
    }

    #[test]
    fn fitted_image_is_centered() {
        let view = fitted(IMAGE, VIEWPORT);
        let width = IMAGE.0 * view.scale;
        assert!(approx(view.offset.0, (VIEWPORT.0 - width) / 2.0));
        assert!(approx(view.offset.1, (VIEWPORT.1 - IMAGE.1 * view.scale) / 2.0));
    }

    #[test]
    fn zoom_keeps_the_point_under_cursor() {
        let view = fitted(IMAGE, VIEWPORT);
        let cursor = (900.0, 500.0);
        let before_x = (cursor.0 - view.offset.0) / view.scale;
        let before_y = (cursor.1 - view.offset.1) / view.scale;

        let zoomed = zoom_at(IMAGE, VIEWPORT, view, cursor, view.scale * 2.0);

        let after_x = (cursor.0 - zoomed.offset.0) / zoomed.scale;
        let after_y = (cursor.1 - zoomed.offset.1) / zoomed.scale;
        assert!(approx(before_x, after_x), "{before_x} vs {after_x}");
        assert!(approx(before_y, after_y), "{before_y} vs {after_y}");
    }

    #[test]
    fn zoom_is_clamped_to_fit_and_max() {
        let view = fitted(IMAGE, VIEWPORT);
        let fit = fit_scale(IMAGE, VIEWPORT);

        let too_small = zoom_at(IMAGE, VIEWPORT, view, (10.0, 10.0), 0.001);
        assert!(approx(too_small.scale, fit));

        let too_big = zoom_at(IMAGE, VIEWPORT, view, (10.0, 10.0), 100.0);
        assert!(approx(too_big.scale, MAX_ZOOM));
    }

    #[test]
    fn clamp_centers_images_smaller_than_viewport() {
        let view = View { scale: 0.1, offset: (-999.0, 999.0) };
        let clamped = clamp((100.0, 100.0), (800.0, 600.0), view);
        assert!(approx(clamped.offset.0, (800.0 - 10.0) / 2.0));
        assert!(approx(clamped.offset.1, (600.0 - 10.0) / 2.0));
    }

    #[test]
    fn clamp_stops_edges_from_entering_viewport() {
        let view = fitted(IMAGE, VIEWPORT);
        let zoomed = zoom_at(IMAGE, VIEWPORT, view, (0.0, 0.0), 2.0);
        let panned = pan(IMAGE, VIEWPORT, zoomed, (10_000.0, 10_000.0));
        assert!(panned.offset.0 <= 0.0);
        assert!(panned.offset.1 <= 0.0);
        assert!(panned.offset.0 >= VIEWPORT.0 - IMAGE.0 * panned.scale);
        assert!(panned.offset.1 >= VIEWPORT.1 - IMAGE.1 * panned.scale);
    }
}
