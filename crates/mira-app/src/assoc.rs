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

    Ok(())
}

pub fn unregister() -> windows_registry::Result<()> {
    let _ = CURRENT_USER.remove_tree(format!("Software\\Classes\\{PROG_ID}"));
    let _ = CURRENT_USER.remove_tree("Software\\Mira");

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
