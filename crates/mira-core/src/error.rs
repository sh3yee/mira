use std::path::PathBuf;

/// Mira 的统一错误类型。UI 层只负责把它变成一句人话。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("读写文件失败：{0}")]
    Io(#[from] std::io::Error),

    #[error("无法解码图片：{0}")]
    Decode(String),

    #[error("无法缩放图片：{0}")]
    Resize(String),

    #[error("无法把 {path:?} 移到回收站：{message}")]
    Trash { path: PathBuf, message: String },

    #[error("无法重命名 {path:?}：{message}")]
    Rename { path: PathBuf, message: String },

    #[error("编辑失败：{0}")]
    Edit(String),
}

pub type Result<T> = std::result::Result<T, Error>;
