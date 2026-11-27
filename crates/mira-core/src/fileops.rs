use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// 删除到回收站（不做二次确认，回收站兜底）。
pub fn delete_to_trash(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    trash::delete(path).map_err(|error| Error::Trash {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}

/// 同目录重命名。`new_name` 是完整的新文件名（含扩展名）。
pub fn rename(path: impl AsRef<Path>, new_name: &str) -> Result<PathBuf> {
    let path = path.as_ref();
    let new_name = new_name.trim();

    if new_name.is_empty() {
        return Err(Error::Rename {
            path: path.to_path_buf(),
            message: "文件名不能为空".to_owned(),
        });
    }
    if new_name.contains(['/', '\\']) {
        return Err(Error::Rename {
            path: path.to_path_buf(),
            message: "文件名不能包含路径分隔符".to_owned(),
        });
    }
    if new_name == "." || new_name == ".." {
        return Err(Error::Rename {
            path: path.to_path_buf(),
            message: "文件名无效".to_owned(),
        });
    }

    let target = path.with_file_name(new_name);
    if target == path {
        return Ok(target);
    }
    if target.exists() {
        return Err(Error::Rename {
            path: path.to_path_buf(),
            message: format!("已存在同名文件：{new_name}"),
        });
    }

    std::fs::rename(path, &target).map_err(|error| Error::Rename {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;

    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mira-fileops-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn renames_within_directory() {
        let dir = temp_dir("rename-ok");
        let source = dir.join("a.png");
        std::fs::write(&source, b"x").unwrap();

        let renamed = rename(&source, "b.png").unwrap();
        assert_eq!(renamed, dir.join("b.png"));
        assert!(renamed.exists());
        assert!(!source.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_path_separators() {
        let dir = temp_dir("rename-sep");
        let source = dir.join("a.png");
        std::fs::write(&source, b"x").unwrap();

        assert!(rename(&source, "../evil.png").is_err());
        assert!(source.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_existing_target() {
        let dir = temp_dir("rename-exists");
        let source = dir.join("a.png");
        std::fs::write(&source, b"x").unwrap();
        std::fs::write(dir.join("b.png"), b"y").unwrap();

        assert!(rename(&source, "b.png").is_err());
        assert!(source.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_name_is_rejected() {
        let dir = temp_dir("rename-empty");
        let source = dir.join("a.png");
        std::fs::write(&source, b"x").unwrap();

        assert!(rename(&source, "   ").is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
