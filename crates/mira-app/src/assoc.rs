//! 文件关联：写 HKCU，不需要管理员权限。
//!
//! `mira --register` 把 Mira 注册成图片的「打开方式」并设为默认；
//! `mira --unregister` 撤销。只动 HKCU，不碰系统级 HKLM。

use std::path::Path;

use windows_registry::CURRENT_USER;

const PROG_ID: &str = "Mira.Image";
const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "gif", "ico"];

pub fn register(exe: &Path) -> windows_registry::Result<()> {
    let exe = exe.to_string_lossy().to_string();

    let prog = CURRENT_USER.create(format!("Software\\Classes\\{PROG_ID}"))?;
    prog.set_string("", "Mira 图片")?;
    prog.create("DefaultIcon")?
        .set_string("", format!("\"{exe}\",0"))?;
    prog.create("shell\\open\\command")?
        .set_string("", format!("\"{exe}\" \"%1\""))?;

    for ext in EXTENSIONS {
        CURRENT_USER
            .create(format!("Software\\Classes\\.{ext}"))?
            .set_string("", PROG_ID)?;
    }

    let capabilities = CURRENT_USER.create("Software\\Mira\\Capabilities")?;
    capabilities.set_string("ApplicationName", "Mira")?;
    capabilities.set_string("ApplicationDescription", "极简图片查看器")?;
    let associations = capabilities.create("FileAssociations")?;
    for ext in EXTENSIONS {
        associations.set_string(format!(".{ext}"), PROG_ID)?;
    }

    CURRENT_USER
        .create("Software\\RegisteredApplications")?
        .set_string("Mira", "Software\\Mira\\Capabilities")?;

    register_context_menu(&exe)?;

    Ok(())
}

/// 资源管理器右键菜单：所有图片类型 + `image` 感知类型下加「用 Mira 打开」
/// 和「设为默认打开方式」。
pub fn register_context_menu(exe: &str) -> windows_registry::Result<()> {
    let mut parents = Vec::new();
    for ext in EXTENSIONS {
        parents.push(format!(
            "Software\\Classes\\SystemFileAssociations\\.{ext}\\shell"
        ));
    }
    parents.push("Software\\Classes\\SystemFileAssociations\\image\\shell".to_owned());

    for parent in parents {
        let open = CURRENT_USER.create(format!("{parent}\\Mira"))?;
        open.set_string("", "用 Mira 打开")?;
        open.set_string("Icon", format!("\"{exe}\",0"))?;
        open.set_string("MultiSelectModel", "Single")?;
        open.create("command")?
            .set_string("", format!("\"{exe}\" \"%1\""))?;

        let default = CURRENT_USER.create(format!("{parent}\\MiraSetDefault"))?;
        default.set_string("", "用 Mira 设为默认打开方式")?;
        default.set_string("Icon", format!("\"{exe}\",0"))?;
        default.set_string("MultiSelectModel", "Single")?;
        default
            .create("command")?
            .set_string("", format!("\"{exe}\" --set-default"))?;
    }
    Ok(())
}

fn unregister_context_menu() {
    for ext in EXTENSIONS {
        let _ = CURRENT_USER.remove_tree(format!(
            "Software\\Classes\\SystemFileAssociations\\.{ext}\\shell\\Mira"
        ));
        let _ = CURRENT_USER.remove_tree(format!(
            "Software\\Classes\\SystemFileAssociations\\.{ext}\\shell\\MiraSetDefault"
        ));
    }
    let _ = CURRENT_USER.remove_tree("Software\\Classes\\SystemFileAssociations\\image\\shell\\Mira");
    let _ =
        CURRENT_USER.remove_tree("Software\\Classes\\SystemFileAssociations\\image\\shell\\MiraSetDefault");
}

/// 打开 Win11「默认应用」设置页并定位到 Mira。
/// Windows 不允许程序静默改默认打开方式，只能把用户送到这里。
pub fn set_default() -> std::io::Result<()> {
    std::process::Command::new("cmd")
        .args([
            "/C",
            "start",
            "",
            "ms-settings:defaultapps?registeredAppUser=Mira",
        ])
        .spawn()
        .map(|_| ())
}

pub fn unregister() -> windows_registry::Result<()> {
    let _ = CURRENT_USER.remove_tree(format!("Software\\Classes\\{PROG_ID}"));
    let _ = CURRENT_USER.remove_tree("Software\\Mira");
    unregister_context_menu();

    let mut options = CURRENT_USER.options();
    options.write();
    if let Ok(key) = options.open("Software\\RegisteredApplications") {
        let _ = key.remove_value("Mira");
    }

    for ext in EXTENSIONS {
        let path = format!("Software\\Classes\\.{ext}");
        let ours = CURRENT_USER
            .open(&path)
            .and_then(|key| key.get_string(""))
            .map(|value| value == PROG_ID)
            .unwrap_or(false);
        if ours {
            let mut options = CURRENT_USER.options();
            options.write();
            if let Ok(key) = options.open(&path) {
                let _ = key.remove_value("");
            }
        }
    }

    Ok(())
}
