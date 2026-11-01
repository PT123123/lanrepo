//! 托盘图标素材。
//!
//! 和 exe 图标、安卓端 ObtainAPK 用同一张图：`assets/source_icon.png`
//! （ObtainAPK 的应用图标）。`assets/make_icon.py` 把它预转成 64x64 的
//! raw RGBA（运行态彩色 / 停止态灰阶），这里直接嵌进二进制 ——
//! 运行时不用带 PNG 解码依赖，也不用在代码里重画一遍。
//!
//! 灰阶 = 服务停着，彩色 = 服务在跑，一眼能看出状态。

/// 运行中：原图彩色。
const TRAY_RUNNING: &[u8] = include_bytes!("../assets/tray_icon_running.rgba");
/// 已停止：灰阶版。
const TRAY_STOPPED: &[u8] = include_bytes!("../assets/tray_icon_stopped.rgba");

const TRAY_SIZE: u32 = 64;

/// 供 tray-icon 用的 Icon。
pub fn make_icon(running: bool) -> tray_icon::Icon {
    let rgba = if running { TRAY_RUNNING } else { TRAY_STOPPED };
    debug_assert_eq!(
        rgba.len(),
        (TRAY_SIZE * TRAY_SIZE * 4) as usize,
        "托盘图标 raw 数据尺寸不对，重新跑 assets/make_icon.py"
    );
    tray_icon::Icon::from_rgba(rgba.to_vec(), TRAY_SIZE, TRAY_SIZE)
        .expect("生成托盘图标失败")
}
