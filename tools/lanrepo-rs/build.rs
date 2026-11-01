//! 给 exe 嵌 Windows 资源：图标 + 版本信息。
//!
//! 没有这一步，任务管理器 / 资源管理器里 lanrepo.exe 就是默认的空白图标，
//! 进程名也只是一行裸的 "lanrepo.exe"。FileDescription 会被任务管理器
//! 当作进程显示名。rc.exe 从 Windows SDK 找（机器上有 10.0.26100）；
//! 万一找不到，winresource 只告警不失败，别让图标挡住构建。

fn main() {
    if std::env::var_os("CARGO_CFG_TARGET_OS").and_then(|v| v.into_string().ok()).as_deref()
        != Some("windows")
    {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/lanrepo.ico");
    res.set("FileDescription", "lanrepo — ObtainAPK 局域网仓库");
    res.set("ProductName", "ObtainAPK lanrepo");
    res.set("OriginalFilename", "lanrepo.exe");
    res.set("FileVersion", env!("CARGO_PKG_VERSION"));
    res.set("ProductVersion", env!("CARGO_PKG_VERSION"));
    res.set("LegalCopyright", "GPL-3.0");
    if let Err(e) = res.compile() {
        println!("cargo:warning=嵌 Windows 资源失败（exe 会没有图标）：{e}");
    }
}
