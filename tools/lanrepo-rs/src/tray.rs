//! Windows 托盘图标。
//!
//! 一个进程两件事：起 HTTP 服务 + 在托盘里常驻。
//! 菜单里的"启动/停止服务"真的能停（服务跑在本进程的一个线程里），
//! 所以托盘图标退出时服务也一起没了，不会留一个孤儿进程占着 8080。
//!
//! 菜单项用 muda 的 `MenuId` + 事件接收器（muda 0.17 没有闭包回调的 API），
//! 事件在 Win32 消息循环里收，处理完再回到循环。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use muda::accelerator::Accelerator;
use muda::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::icon::make_icon;
use crate::server::RepoService;

pub const ID_OPEN: &str = "open";
pub const ID_COPY: &str = "copy";
pub const ID_STATUS: &str = "status";
pub const ID_TOGGLE: &str = "toggle";
pub const ID_AUTOSTART: &str = "autostart";
pub const ID_QUIT: &str = "quit";

/// 托盘要执行的动作，由主循环处理。
#[derive(Debug, Clone)]
pub enum TrayAction {
    Open,
    CopyUrl,
    ToggleService,
    ToggleAutostart,
    Quit,
}

pub struct TrayApp {
    pub service: Arc<RepoService>,
    pub actions: Arc<Mutex<Vec<TrayAction>>>,
    pub quit: Arc<AtomicBool>,
    icon: Mutex<Option<TrayIcon>>,
}

impl TrayApp {
    pub fn new(service: Arc<RepoService>) -> Self {
        Self {
            service,
            actions: Arc::new(Mutex::new(Vec::new())),
            quit: Arc::new(AtomicBool::new(false)),
            icon: Mutex::new(None),
        }
    }

    fn push(&self, action: TrayAction) {
        if let Ok(mut actions) = self.actions.lock() {
            actions.push(action);
        }
    }

    fn build_menu(&self) -> Menu {
        let running = self.service.running();
        let autostart_on = crate::autostart::autostart_enabled();

        let menu = Menu::new();

        let open = MenuItem::with_id(ID_OPEN, "打开管理界面", true, None::<Accelerator>);
        let copy = MenuItem::with_id(ID_COPY, "复制局域网地址", true, None::<Accelerator>);
        let _ = menu.append(&open);
        let _ = menu.append(&copy);
        let _ = menu.append(&PredefinedMenuItem::separator());

        let status = MenuItem::with_id(
            ID_STATUS,
            if running {
                "服务：运行中"
            } else {
                "服务：已停止"
            },
            false,
            None::<Accelerator>,
        );
        let toggle = MenuItem::with_id(
            ID_TOGGLE,
            if running {
                "停止服务"
            } else {
                "启动服务"
            },
            true,
            None::<Accelerator>,
        );
        let _ = menu.append(&status);
        let _ = menu.append(&toggle);
        let _ = menu.append(&PredefinedMenuItem::separator());

        let autostart = CheckMenuItem::with_id(
            ID_AUTOSTART,
            "开机自启",
            true,
            autostart_on,
            None::<Accelerator>,
        );
        let _ = menu.append(&autostart);
        let _ = menu.append(&PredefinedMenuItem::separator());

        let quit = MenuItem::with_id(ID_QUIT, "退出", true, None::<Accelerator>);
        let _ = menu.append(&quit);

        menu
    }

    pub fn install(&self) -> Result<(), String> {
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(self.build_menu()))
            .with_tooltip("ObtainAPK 局域网仓库")
            .with_menu_on_left_click(false)
            .with_icon(make_icon(self.service.running()))
            .build()
            .map_err(|e| format!("建托盘图标失败：{e}"))?;

        if let Ok(mut slot) = self.icon.lock() {
            *slot = Some(tray);
        }
        Ok(())
    }

    /// 更新图标和菜单（服务状态变了之后调）。
    pub fn refresh(&self) {
        let Ok(slot) = self.icon.lock() else { return };
        let Some(tray) = slot.as_ref() else { return };
        let _ = tray.set_icon(Some(make_icon(self.service.running())));
        let _ = tray.set_menu(Some(Box::new(self.build_menu())));
    }

    /// 处理一个菜单事件，返回是否应该退出。
    pub fn handle_menu_event(&self, event: &MenuEvent) -> bool {
        let id = event.id().as_ref();
        match id {
            ID_OPEN => self.push(TrayAction::Open),
            ID_COPY => self.push(TrayAction::CopyUrl),
            ID_TOGGLE => self.push(TrayAction::ToggleService),
            ID_AUTOSTART => self.push(TrayAction::ToggleAutostart),
            ID_QUIT => {
                self.push(TrayAction::Quit);
                self.quit.store(true, Ordering::SeqCst);
            }
            _ => {}
        }
        self.quit.load(Ordering::SeqCst)
    }

    /// 左键单击托盘图标：直接打开管理界面。
    pub fn handle_tray_event(&self, event: &TrayIconEvent) {
        if let TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            self.push(TrayAction::Open);
        }
    }

    /// 取出并清空待处理动作。
    pub fn take_actions(&self) -> Vec<TrayAction> {
        let Ok(mut actions) = self.actions.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut *actions)
    }
}
