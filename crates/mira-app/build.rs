//! 把 assets/mira.ico 与版本信息编进 exe（资源管理器 / 任务栏 / 开始菜单显示）。
//! 只影响 Windows 目标；其它平台直接跳过。

fn main() {
    println!("cargo:rerun-if-changed=../../assets/mira.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winres::WindowsResource::new();
    res.set_icon("../../assets/mira.ico");
    res.set("ProductName", "Mira");
    res.set("FileDescription", "Mira — 极简看图器");
    res.set("LegalCopyright", "MIT / Apache-2.0");
    res.set("OriginalFilename", "mira.exe");
    res.set_version_info(winres::VersionInfo::FILEVERSION, 0x0001_0000_0000_0000);
    res.set_version_info(winres::VersionInfo::PRODUCTVERSION, 0x0001_0000_0000_0000);
    if let Err(err) = res.compile() {
        eprintln!("winres: 图标资源未能嵌入（{err}），exe 仍可正常构建");
    }
}
