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

    // 版本号跟 Cargo.toml 走，避免两处手改漂移。
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let mut parts = version.split('.').map(|part| {
        part.parse::<u64>()
            .unwrap_or(0)
            .min(0xffff)
    });
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let packed = (major << 48) | (minor << 32) | (patch << 16);
    res.set_version_info(winres::VersionInfo::FILEVERSION, packed);
    res.set_version_info(winres::VersionInfo::PRODUCTVERSION, packed);
    res.set("FileVersion", &version);
    res.set("ProductVersion", &version);
    if let Err(err) = res.compile() {
        eprintln!("winres: 图标资源未能嵌入（{err}），exe 仍可正常构建");
    }
}
