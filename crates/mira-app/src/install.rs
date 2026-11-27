//! 安装 / 卸载：不需要管理员，全部落在当前用户下。
//!
//! - 程序复制到 `%LOCALAPPDATA%\Mira\mira.exe`
//! - 开始菜单快捷方式（mslnk 纯 Rust 生成 .lnk）
//! - 文件关联 + 资源管理器右键菜单（`assoc`）
//! - 「设置 → 应用」里的卸载项（HKCU Uninstall）
//!
//! `MIRA_INSTALL_DIR` 可覆盖安装目录（测试用）；`MIRA_SILENT=1` 时不弹框、只打印。

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows_registry::CURRENT_USER;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO, MessageBoxW,
};

use crate::assoc;

const APP: &str = "Mira";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn install_dir() -> PathBuf {
    std::env::var_os("MIRA_INSTALL_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(APP)
        })
}

pub fn installed_exe() -> PathBuf {
    install_dir().join("mira.exe")
}

fn start_menu_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|dir| {
        PathBuf::from(dir)
            .join("Microsoft\\Windows\\Start Menu\\Programs")
            .join(format!("{APP}.lnk"))
    })
}

pub fn install() -> Result<String, String> {
    let dir = install_dir();
    std::fs::create_dir_all(&dir).map_err(|error| format!("创建 {} 失败：{error}", dir.display()))?;

    let current = std::env::current_exe().map_err(|error| format!("找不到自身路径：{error}"))?;
    let target = installed_exe();
    if current != target {
        std::fs::copy(&current, &target)
            .map_err(|error| format!("复制到 {} 失败：{error}", target.display()))?;
    }
    let exe = target.to_string_lossy().to_string();

    assoc::register(&target).map_err(|error| format!("写文件关联失败：{error}"))?;

    if let Some(link) = start_menu_dir() {
        if let Some(parent) = link.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut shortcut = mslnk::ShellLink::new(&target)
            .map_err(|error| format!("生成快捷方式失败：{error}"))?;
        shortcut.set_name(Some(APP.to_owned()));
        shortcut.set_icon_location(Some(exe.clone()));
        shortcut
            .create_lnk(&link)
            .map_err(|error| format!("写入 {} 失败：{error}", link.display()))?;
    }

    write_uninstall_entry(&target)?;
    let software = CURRENT_USER.create("Software\\Mira").map_err(|error| error.to_string())?;
    let _ = software.set_string("InstallDir", dir.to_string_lossy().to_string());
    let _ = software.set_string("Version", env!("CARGO_PKG_VERSION"));

    Ok(format!(
        "Mira 已安装到：\n{}\n\n已添加：开始菜单快捷方式、右键菜单（用 Mira 打开 / 设为默认打开方式）、图片文件关联。\n卸载：设置 → 应用 → Mira，或运行 mira.exe --uninstall",
        dir.display()
    ))
}

pub fn uninstall() -> Result<String, String> {
    let dir = install_dir();

    let _ = assoc::unregister();

    if let Some(link) = start_menu_dir() {
        let _ = std::fs::remove_file(link);
    }

    let _ = CURRENT_USER.remove_tree("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Mira");
    let _ = CURRENT_USER.remove_tree("Software\\Mira");

    // 窗口位置记忆是运行数据，跟着卸载一起清掉
    let _ = std::fs::remove_file(dir.join("window.txt"));

    // 先直接删（从安装目录外运行 uninstall 时这一步就成功）；
    // 再排一个延时删除兜底：从安装目录里的 exe 运行时，必须等进程退出才能删掉自己。
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Start-Sleep -Seconds 2; Remove-Item -LiteralPath '{}' -Recurse -Force -ErrorAction SilentlyContinue",
        path
    );
    let _ = std::process::Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    Ok("Mira 已卸载。".to_owned())
}

fn write_uninstall_entry(exe: &Path) -> Result<(), String> {
    let dir = install_dir();
    let exe = exe.to_string_lossy().to_string();
    let key = CURRENT_USER
        .create("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Mira")
        .map_err(|error| error.to_string())?;
    key.set_string("DisplayName", APP).map_err(|error| error.to_string())?;
    key.set_string("DisplayVersion", env!("CARGO_PKG_VERSION"))
        .map_err(|error| error.to_string())?;
    key.set_string("Publisher", APP).map_err(|error| error.to_string())?;
    key.set_string("InstallLocation", dir.to_string_lossy().to_string())
        .map_err(|error| error.to_string())?;
    key.set_string("DisplayIcon", format!("\"{exe}\",0"))
        .map_err(|error| error.to_string())?;
    key.set_string("UninstallString", format!("\"{exe}\" --uninstall"))
        .map_err(|error| error.to_string())?;
    key.set_string("QuietUninstallString", format!("\"{exe}\" --uninstall --quiet"))
        .map_err(|error| error.to_string())?;
    let size = std::fs::metadata(&dir.join("mira.exe"))
        .map(|meta| (meta.len() / 1024) as u32)
        .unwrap_or(0);
    let _ = key.set_u32("EstimatedSize", size);
    let _ = key.set_u32("NoModify", 1);
    let _ = key.set_u32("NoRepair", 1);
    Ok(())
}

// ---- 提示框（安装/卸载是双击运行的，没有控制台） ----

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn notify(message: &str, error: bool) {
    let quiet = std::env::var_os("MIRA_SILENT").is_some()
        || std::env::var_os("MIRA_QUIET").is_some()
        || std::env::args().any(|arg| arg == "--quiet" || arg == "--silent");
    // 静默模式下成功不打扰，失败仍然要弹出来
    if quiet && !error {
        println!("{message}");
        return;
    }
    let text = wide(message);
    let title = wide(APP);
    let icon = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | icon,
        );
    }
}

pub fn confirm(message: &str) -> bool {
    if std::env::var_os("MIRA_SILENT").is_some() {
        return true;
    }
    let text = wide(message);
    let title = wide(APP);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}
