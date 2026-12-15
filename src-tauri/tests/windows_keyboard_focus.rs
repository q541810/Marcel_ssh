//! 真实的 Windows 消息队列与 Tauri 窗口，不启动 WebView 或应用服务。
#![cfg(windows)]

use std::{sync::mpsc, thread, time::Duration};
use tauri::test::{mock_context, noop_assets};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::VK_MENU,
    WindowsAndMessaging::{
        GetQueueStatus, SendMessageW, SendNotifyMessageW, QS_SENDMESSAGE, WM_KILLFOCUS, WM_SYSKEYUP,
    },
};

#[test]
fn alt_release_does_not_deadlock_when_focus_changes() {
    let (done, finished) = mpsc::channel();
    let ui = thread::spawn(move || {
        let app = tauri::Builder::default()
            .any_thread()
            .build(mock_context(noop_assets()))
            .unwrap();
        let window = tauri::window::WindowBuilder::new(&app, "keyboard-focus")
            .visible(false)
            .build()
            .unwrap();
        let hwnd = window.hwnd().unwrap().0;
        let handle = hwnd as isize;

        // 跨线程发送的失焦消息会等到窗口线程下次查消息时进入窗口过程。
        // join 不泵消息，同线程发送 Alt 松开则直接进入窗口过程。
        // SAFETY: 窗口在两次发送期间存活，消息参数均为值，不含借用指针。
        thread::spawn(move || unsafe {
            assert_ne!(SendNotifyMessageW(handle as _, WM_KILLFOCUS, 0, 0), 0);
        })
        .join()
        .unwrap();
        unsafe {
            assert_ne!(GetQueueStatus(QS_SENDMESSAGE) >> 16, 0);
            SendMessageW(hwnd, WM_SYSKEYUP, VK_MENU as usize, 0xc138_0001u32 as isize);
        }
        done.send(()).unwrap();
    });
    if let Err(mpsc::RecvTimeoutError::Timeout) = finished.recv_timeout(Duration::from_secs(10)) {
        panic!("Alt 松开与失焦重叠后，Windows 窗口线程没有返回");
    }
    ui.join().unwrap();
}
