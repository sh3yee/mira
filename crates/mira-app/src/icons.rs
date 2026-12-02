//! 内置线性图标（Lucide，ISC）。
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
    };
}

icon_assets!(
    "crop",
    "rotate",
    "rotate-left",
    "annotate",
    "mosaic",
    "adjust",
    "filter",
    "watermark",
    "sticker",
    "ai",
    "insert",
    "text",
    "cutout",
    "erase",
    "clarity",
    "flip-h",
    "flip-v",
    "window-min",
    "window-max",
    "window-restore",
    "window-close",
    "back",
    "undo",
    "redo",
);

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(icon_bytes(path).map(Cow::Borrowed))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// 图标的资源路径；配合 `gpui::svg().path(icon_path(name))`。
pub(crate) fn icon_path(name: &'static str) -> &'static str {
    match name {
        "crop" => "icons/crop.svg",
        "rotate" => "icons/rotate.svg",
        "rotate-left" => "icons/rotate-left.svg",
        "annotate" => "icons/annotate.svg",
        "mosaic" => "icons/mosaic.svg",
        "adjust" => "icons/adjust.svg",
        "filter" => "icons/filter.svg",
        "watermark" => "icons/watermark.svg",
        "sticker" => "icons/sticker.svg",
        "ai" => "icons/ai.svg",
        "insert" => "icons/insert.svg",
        "text" => "icons/text.svg",
        "cutout" => "icons/cutout.svg",
        "erase" => "icons/erase.svg",
        "clarity" => "icons/clarity.svg",
        "flip-h" => "icons/flip-h.svg",
        "flip-v" => "icons/flip-v.svg",
        "window-min" => "icons/window-min.svg",
        "window-max" => "icons/window-max.svg",
        "window-restore" => "icons/window-restore.svg",
        "window-close" => "icons/window-close.svg",
        "back" => "icons/back.svg",
        "undo" => "icons/undo.svg",
        "redo" => "icons/redo.svg",
        _ => "icons/crop.svg",
    }
}
