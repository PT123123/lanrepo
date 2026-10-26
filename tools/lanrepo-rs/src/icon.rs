//! 托盘图标素材。
//!
//! 没有外部图标文件，直接用代码画：紫色渐变圆角方块 + 白色下载箭头。
//! 服务停的时候换灰色，这样一眼能看出服务在不在跑。
//!
//! Python 版用 Pillow 画；这里直接生成 RGBA 像素数组，
//! 省掉一个依赖，也省掉 Pillow 那几 MB 常驻内存。

/// 运行中：indigo-500 → violet-500。
const RUNNING_TOP: (u8, u8, u8) = (99, 102, 241);
const RUNNING_BOTTOM: (u8, u8, u8) = (139, 92, 246);
/// 已停止：灰。
const STOPPED_TOP: (u8, u8, u8) = (120, 124, 132);
const STOPPED_BOTTOM: (u8, u8, u8) = (86, 90, 98);

/// 生成托盘图标（RGBA，尺寸 size×size）。
pub fn make_icon_rgba(size: u32, running: bool) -> Vec<u8> {
    let unit = size as f32;
    let mut pixels = vec![0u8; (size * size * 4) as usize];

    let (top, bottom) = if running {
        (RUNNING_TOP, RUNNING_BOTTOM)
    } else {
        (STOPPED_TOP, STOPPED_BOTTOM)
    };

    let radius = unit * 0.22;
    let shaft_half = unit * 0.055;
    let white = (255u8, 255u8, 255u8);

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            // 圆角矩形遮罩（4x4 超采样做抗锯齿）。
            let coverage = rounded_rect_coverage(fx, fy, unit, unit, radius);
            if coverage <= 0.0 {
                continue;
            }

            // 垂直渐变。
            let t = (fy / unit).clamp(0.0, 1.0);
            let mut r = top.0 as f32 + (bottom.0 as f32 - top.0 as f32) * t;
            let mut g = top.1 as f32 + (bottom.1 as f32 - top.1 as f32) * t;
            let mut b = top.2 as f32 + (bottom.2 as f32 - top.2 as f32) * t;

            // 白色箭头（竖杆 + 三角头 + 底部横线）。
            let in_shaft = fx >= unit / 2.0 - shaft_half
                && fx <= unit / 2.0 + shaft_half
                && fy >= unit * 0.16
                && fy <= unit * 0.52;
            let in_head = (fy >= unit * 0.47 && fy <= unit * 0.69)
                && (fx - unit / 2.0).abs() <= (unit * 0.66 - unit * 0.34) / 2.0
                    * (1.0 - (fy - unit * 0.47) / (unit * 0.69 - unit * 0.47));
            let in_tray = fy >= unit * 0.75
                && fy <= unit * 0.81
                && fx >= unit * 0.26
                && fx <= unit * 0.74;
            let in_round_tray = rounded_rect_coverage(fx, fy, unit * 0.48, unit * 0.06, unit * 0.03)
                > 0.0
                && in_tray;

            if in_shaft || in_head || in_round_tray {
                r = white.0 as f32;
                g = white.1 as f32;
                b = white.2 as f32;
            }

            let idx = ((y * size + x) * 4) as usize;
            pixels[idx] = r as u8;
            pixels[idx + 1] = g as u8;
            pixels[idx + 2] = b as u8;
            pixels[idx + 3] = (coverage * 255.0) as u8;
        }
    }

    pixels
}

/// 圆角矩形在 (x, y) 处的覆盖率（4x4 超采样）。
fn rounded_rect_coverage(x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    // 相对坐标：把点映射到 [-1, 1] 的角落判定。
    let cx = x - w / 2.0;
    let cy = y - h / 2.0;
    let hw = w / 2.0 - radius;
    let hh = h / 2.0 - radius;
    let qx = (cx.abs() - hw).max(0.0);
    let qy = (cy.abs() - hh).max(0.0);
    let dist = (qx * qx + qy * qy).sqrt();
    if dist <= radius {
        return 1.0;
    }
    if dist >= radius + 1.0 {
        return 0.0;
    }
    // 边缘一像素内的线性过渡。
    1.0 - (dist - radius)
}

/// 供 tray-icon 用的 Icon。
pub fn make_icon(size: u32, running: bool) -> tray_icon::Icon {
    let rgba = make_icon_rgba(size, running);
    tray_icon::Icon::from_rgba(rgba, size, size).expect("生成托盘图标失败")
}
