//! 单实例互斥体。
//!
//! 保证同一个用户下只有一个托盘图标。已经有人跑着就直接退出，
//! 而不是再开一个图标、抢 8080 端口。
//!
//! 看门狗也用它判断「主任务还在不在」。

use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

/// 互斥体名字的 UTF-16 静态数组（含结尾 NUL）。
///
/// 用静态数组而不是 `w!` 宏：宏要求字面量，而这里想要一个能放进
/// `const` 的常量。数组是 `'static` 的，指针一直有效。
const MUTEX_NAME_UTF16: &[u16] = &[
    b'L' as u16,
    b'o' as u16,
    b'c' as u16,
    b'a' as u16,
    b'l' as u16,
    b'\\' as u16,
    b'l' as u16,
    b'a' as u16,
    b'n' as u16,
    b'r' as u16,
    b'e' as u16,
    b'p' as u16,
    b'o' as u16,
    b'-' as u16,
    b'u' as u16,
    b'i' as u16,
    b'-' as u16,
    b't' as u16,
    b'r' as u16,
    b'a' as u16,
    b'y' as u16,
    0,
];

#[inline]
fn mutex_name() -> windows::core::PCWSTR {
    windows::core::PCWSTR(MUTEX_NAME_UTF16.as_ptr())
}

/// 抢互斥体。抢不到说明已经有实例了。
pub fn acquire_single_instance() -> bool {
    unsafe {
        let handle = CreateMutexW(None, false, mutex_name());
        let Ok(handle) = handle else {
            // 抢不到锁不该让程序起不来，放行。
            return true;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return false;
        }
        // 句柄必须留着 —— 释放了互斥体就没意义了。
        //
        // 注意：HANDLE 是 Copy 类型，`std::mem::forget` 对它**无效**（编译期就
        // 会警告），句柄照样被 CloseHandle 掉。这里用 Box::leak 把它挪进堆里，
        // 故意泄漏到进程结束。
        let boxed = Box::new(handle);
        Box::leak(boxed);
        true
    }
}

/// 界面窗口的互斥体（和托盘的互斥体分开）：同一个人只允许开一个窗口。
const WINDOW_MUTEX_UTF16: &[u16] = &[
    b'L' as u16,
    b'o' as u16,
    b'c' as u16,
    b'a' as u16,
    b'l' as u16,
    b'\\' as u16,
    b'l' as u16,
    b'a' as u16,
    b'n' as u16,
    b'r' as u16,
    b'e' as u16,
    b'p' as u16,
    b'o' as u16,
    b'-' as u16,
    b'w' as u16,
    b'i' as u16,
    b'n' as u16,
    b'd' as u16,
    b'o' as u16,
    b'w' as u16,
    0,
];

/// 抢窗口互斥体。抢到了就由本次进程负责画窗口，退出时自动释放。
pub fn acquire_window_instance() -> bool {
    unsafe {
        let handle = CreateMutexW(
            None,
            false,
            windows::core::PCWSTR(WINDOW_MUTEX_UTF16.as_ptr()),
        );
        let Ok(handle) = handle else {
            return true;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return false;
        }
        Box::leak(Box::new(handle));
        true
    }
}

/// 检查是不是已经有托盘实例在跑。
pub fn tray_running() -> bool {
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, mutex_name()) else {
            // 探不到就当有人在跑，别重复启动。
            return true;
        };
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let _ = CloseHandle(handle);
        exists
    }
}
