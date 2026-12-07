//! 内置线性图标（Kubai Icons，24 网格 / 2px 圆头线条）。
//!
//! GPUI 没有自带图标集；把 SVG 编进二进制，运行时用 `svg().path(...)`
//! 渲染，`stroke="currentColor"` 跟随 `text_color`。

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

pub(crate) struct Assets;

macro_rules! icon_assets {
    ($($name:literal),* $(,)?) => {
        fn icon_bytes(path: &str) -> Option<&'static [u8]> {
            Some(match path {
                $(concat!("icons/", $name, ".svg") => include_bytes!(concat!("../assets/icons/", $name, ".svg")) as &'static [u8],)*
                _ => return None,
            })
        }

        /// 图标的资源路径；配合 `gpui::svg().path(icon_path(name))`。
        pub(crate) fn icon_path(name: &'static str) -> &'static str {
            match name {
                $($name => concat!("icons/", $name, ".svg"),)*
                _ => "icons/crop.svg",
            }
        }
    };
}

icon_assets!(
    "adjust",
    "ai",
    "annotate",
    "arrow",
    "back",
    "brush",
    "check",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "chevron-up",
    "circle",
    "clarity",
    "crop",
    "cross",
    "cutout",
    "ellipse",
    "erase",
    "filter",
    "flag",
    "flip-h",
    "flip-v",
    "grid",
    "insert",
    "line",
    "link",
    "lock",
    "material",
    "more",
    "mosaic",
    "no-fill",
    "number",
    "plus",
    "question",
    "rectangle",
    "redo",
    "rotate",
    "rotate-left",
    "square",
    "star",
    "sticker",
    "text",
    "tool-arrow",
    "tool-brush",
    "tool-check",
    "tool-cross",
    "tool-ellipse",
    "tool-flag",
    "tool-line",
    "tool-number",
    "tool-question",
    "tool-rectangle",
    "tool-text",
    "undo",
    "unlink",
    "unlock",
    "watermark",
    "window-close",
    "window-max",
    "window-min",
    "window-restore",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(icon_bytes(path).map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
