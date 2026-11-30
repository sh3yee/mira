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

/// 覆盖保存前把原文件复制到 `%LOCALAPPDATA%\Mira\backups`。
/// 返回备份路径；原文件不存在时返回 `None`。
pub fn backup_file(path: impl AsRef<Path>) -> Result<Option<PathBuf>> {
    let path = path.as_ref();
    if !path.exists() {
        return Ok(None);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Mira")
        .join("backups");
    backup_file_to(path, &base).map(Some)
}

/// `backup_file` 的可测试版本：备份到指定目录，并只保留最近 20 份。
pub fn backup_file_to(path: &Path, backup_dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(backup_dir)?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".to_owned());
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_string())
        .unwrap_or_default();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);

    let file_name = |serial: u32| {
        let suffix = if extension.is_empty() {
            String::new()
        } else {
            format!(".{extension}")
        };
        format!("{stem}-{stamp}-{serial}{suffix}")
    };

    let mut serial = 0;
    let target = loop {
        let candidate = backup_dir.join(file_name(serial));
        if !candidate.exists() {
            break candidate;
        }
        serial += 1;
        if serial > 1_000 {
            return Err(Error::Edit("备份文件名冲突过多".to_owned()));
        }
    };

    std::fs::copy(path, &target)?;
    prune_backups(backup_dir, &stem, 20);
    Ok(target)
}

fn prune_backups(dir: &Path, stem: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let prefix = format!("{stem}-");
    let mut backups: Vec<(PathBuf, std::time::SystemTime)> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with(&prefix) {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((entry.path(), modified))
        })
        .collect();
    if backups.len() <= keep {
        return;
    }
    backups.sort_by_key(|(_, modified)| *modified);
    for (path, _) in backups.iter().take(backups.len() - keep) {
        let _ = std::fs::remove_file(path);
    }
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

    #[test]
    fn backup_copies_original_bytes() {
        let dir = temp_dir("backup");
        let source = dir.join("photo.png");
        std::fs::write(&source, b"original").unwrap();
        let backups = dir.join("backups");

        let target = backup_file_to(&source, &backups).unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"original");
        assert_eq!(std::fs::read(&source).unwrap(), b"original");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
