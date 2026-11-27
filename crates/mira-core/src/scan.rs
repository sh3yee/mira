use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use crate::Result;

pub const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "gif", "ico"];

pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(ext)))
        .unwrap_or(false)
}

/// 同目录下的所有图片，按自然序（img2 < img10）。
pub fn siblings(path: &Path) -> Result<Vec<PathBuf>> {
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };

    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let candidate = entry.path();
        if is_supported(&candidate) {
            files.push(candidate);
        }
    }

    files.sort_by(|a, b| natural_name(a).cmp(&natural_name(b)).then_with(|| a.cmp(b)));
    Ok(files)
}

/// 上一张 / 下一张。找不到当前文件时返回 (None, None)。
pub fn neighbors(path: &Path) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
    let files = siblings(path)?;

    let index = files.iter().position(|candidate| candidate == path).or_else(|| {
        let target = std::fs::canonicalize(path).ok()?;
        files
            .iter()
            .position(|candidate| std::fs::canonicalize(candidate).ok().as_deref() == Some(target.as_path()))
    });

    Ok(match index {
        Some(i) => (
            i.checked_sub(1).map(|j| files[j].clone()),
            files.get(i + 1).cloned(),
        ),
        None => (None, None),
    })
}

/// 把文件名拆成「文字段 / 数字段」，数字段补零到 20 位，直接按字符串比较即得自然序。
fn natural_name(path: &Path) -> Vec<String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut parts = Vec::new();
    let mut current = String::new();
    let mut current_is_digit: Option<bool> = None;

    for ch in name.chars() {
        let is_digit = ch.is_ascii_digit();
        if let Some(previous) = current_is_digit
            && previous != is_digit
        {
            parts.push(std::mem::take(&mut current));
        }
        current_is_digit = Some(is_digit);
        current.push(ch);
    }
    if !current.is_empty() {
        parts.push(current);
    }

    parts
        .into_iter()
        .map(|part| {
            if part.chars().all(|ch| ch.is_ascii_digit()) {
                format!("{part:0>20}")
            } else {
                part
            }
        })
        .collect()
}

/// 自然序比较，供 UI 或测试复用。
pub fn natural_cmp(a: &Path, b: &Path) -> Ordering {
    natural_name(a).cmp(&natural_name(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "mira-scan-{}-{}-{tag}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn touch(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sorts_naturally_and_filters_extensions() {
        let dir = TempDir::new("sort");
        dir.touch("img10.jpg");
        dir.touch("img2.jpg");
        dir.touch("IMG1.JPG");
        dir.touch("notes.txt");

        let names: Vec<String> = siblings(&dir.0.join("img2.jpg"))
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec!["IMG1.JPG", "img2.jpg", "img10.jpg"]);
    }

    #[test]
    fn finds_previous_and_next() {
        let dir = TempDir::new("neighbors");
        dir.touch("a.png");
        let middle = dir.touch("b.png");
        dir.touch("c.png");

        let (previous, next) = neighbors(&middle).unwrap();
        assert_eq!(previous.unwrap().file_name().unwrap(), "a.png");
        assert_eq!(next.unwrap().file_name().unwrap(), "c.png");
    }

    #[test]
    fn first_and_last_have_one_side_missing() {
        let dir = TempDir::new("edges");
        let first = dir.touch("a.png");
        dir.touch("b.png");

        let (previous, next) = neighbors(&first).unwrap();
        assert!(previous.is_none());
        assert!(next.is_some());
    }
}
