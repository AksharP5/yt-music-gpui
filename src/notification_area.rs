//! The Windows notification area icon, which also keeps a windowless player reachable.
//! Its hidden window belongs to GPUI's thread, so GPUI's message loop delivers
//! the icon's clicks and the shell's messages without another thread.

use crate::media_controls::TrayControls;
use std::{cell::Cell, io, ptr::null, rc::Rc};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, FALSE, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM,
        },
        Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI},
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NIM_SETVERSION, NIN_SELECT, NINF_KEY, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AllowSetForegroundWindow, AppendMenuW, CreateIcon, CreatePopupMenu,
                CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, EndMenu,
                FindWindowW, GWLP_USERDATA, GetSystemMetrics, GetWindowLongPtrW,
                GetWindowThreadProcessId, HMENU, IsWindow, MF_GRAYED, MF_SEPARATOR, MF_STRING,
                PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
                SM_MENUDROPALIGNMENT, SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW,
                TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenuEx,
                USER_DEFAULT_SCREEN_DPI, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DISPLAYCHANGE,
                WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
            },
        },
    },
    w,
};

const CLASS: windows_sys::core::PCWSTR = w!("yt-music-gpui::NotificationIcon");
/// Posted by a second launch to open the window.
const SHOW: u32 = WM_APP;
const ICON_MESSAGE: u32 = WM_APP + 1;
const KEY_SELECT: u32 = NIN_SELECT | NINF_KEY;
const PLAY_PAUSE_ITEM: usize = 1;
const NEXT_ITEM: usize = 2;
const PREVIOUS_ITEM: usize = 3;
const SHOW_ITEM: usize = 4;
const QUIT_ITEM: usize = 5;

#[derive(Debug, PartialEq)]
pub enum Request {
    PlayPause,
    Next,
    Previous,
    Show,
    Quit,
    /// The icon is gone, or the wrong size after the display's scaling changed.
    Replace,
}

/// The icon's pixel size: the shell draws it at the small icon size of the main display.
pub fn size() -> u32 {
    let (mut dpi, mut vertical) = (USER_DEFAULT_SCREEN_DPI, USER_DEFAULT_SCREEN_DPI);
    let size = unsafe {
        let display = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        GetDpiForMonitor(display, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical);
        GetSystemMetricsForDpi(SM_CXSMICON, dpi)
    };
    u32::try_from(size)
        .ok()
        .filter(|size| *size > 0)
        .unwrap_or(16)
}

/// Removed from the notification area when dropped.
pub struct NotificationIcon {
    window: HWND,
    state: Rc<State>,
}

struct State {
    data: NOTIFYICONDATAW,
    size: u32,
    taskbar_created: u32,
    controls: Cell<TrayControls>,
    menu_open: Cell<bool>,
    requests: async_channel::Sender<Request>,
}

impl Drop for State {
    fn drop(&mut self) {
        if !self.data.hIcon.is_null() {
            unsafe { DestroyIcon(self.data.hIcon) };
        }
    }
}

impl NotificationIcon {
    /// Adds a square icon from straight-alpha BGRA pixels, `size` on each side.
    /// Fails when there is no notification area to add it to.
    pub fn add(
        size: u32,
        bgra: &[u8],
        controls: TrayControls,
        requests: async_channel::Sender<Request>,
    ) -> io::Result<Self> {
        let module = unsafe { GetModuleHandleW(null()) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: module,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0
            && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
        {
            return Err(io::Error::last_os_error());
        }
        let side = i32::try_from(size).map_err(io::Error::other)?;
        if bgra.len() != size as usize * size as usize * 4 {
            return Err(io::Error::other("The icon's pixels do not match its size"));
        }
        // The alpha channel decides transparency; the mask only has to exist.
        let mask = vec![0_u8; size.div_ceil(16) as usize * 2 * size as usize];
        let image = unsafe { CreateIcon(module, side, side, 1, 32, mask.as_ptr(), bgra.as_ptr()) };
        if image.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: ICON_MESSAGE,
            hIcon: image,
            ..Default::default()
        };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        for (tip, unit) in data.szTip.iter_mut().zip("YouTube Music".encode_utf16()) {
            *tip = unit;
        }
        // A hidden top-level window, not a message-only one: only top-level
        // windows hear the shell announce a restarted taskbar.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                null(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                null(),
            )
        };
        if window.is_null() {
            let error = io::Error::last_os_error();
            unsafe { DestroyIcon(image) };
            return Err(error);
        }
        data.hWnd = window;
        let icon = Self {
            window,
            state: Rc::new(State {
                data,
                size,
                taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
                controls: Cell::new(controls),
                menu_open: Cell::new(false),
                requests,
            }),
        };
        unsafe { SetWindowLongPtrW(icon.window, GWLP_USERDATA, Rc::as_ptr(&icon.state) as isize) };
        if !icon.state.register() {
            return Err(io::Error::other(
                "Windows has no notification area to show the icon in",
            ));
        }
        Ok(icon)
    }

    pub fn set_controls(&self, controls: TrayControls) {
        self.state.controls.set(controls);
    }
}

impl Drop for NotificationIcon {
    fn drop(&mut self) {
        unsafe {
            // Detach state and end any modal TrackPopupMenuEx loop before destroying the window.
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            if self.state.menu_open.get() {
                EndMenu();
            }
            Shell_NotifyIconW(NIM_DELETE, &self.state.data);
            DestroyWindow(self.window);
        }
    }
}

impl State {
    fn register(&self) -> bool {
        unsafe {
            Shell_NotifyIconW(NIM_ADD, &self.data) != FALSE
                && Shell_NotifyIconW(NIM_SETVERSION, &self.data) != FALSE
        }
    }

    fn request(&self, request: Request) {
        let _ = self.requests.try_send(request);
    }

    fn build_menu(&self) -> HMENU {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return menu;
        }
        let controls = self.controls.get();
        let flags = |enabled| {
            if enabled {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            }
        };
        let play_pause = if controls.playing {
            w!("Pause")
        } else {
            w!("Play")
        };
        unsafe {
            AppendMenuW(
                menu,
                flags(controls.can_play_pause),
                PLAY_PAUSE_ITEM,
                play_pause,
            );
            AppendMenuW(menu, flags(controls.can_go_next), NEXT_ITEM, w!("Next"));
            AppendMenuW(
                menu,
                flags(controls.can_go_previous),
                PREVIOUS_ITEM,
                w!("Previous"),
            );
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            AppendMenuW(menu, MF_STRING, SHOW_ITEM, w!("Show"));
            AppendMenuW(menu, MF_STRING, QUIT_ITEM, w!("Quit"));
            SetMenuDefaultItem(menu, SHOW_ITEM as u32, FALSE as u32);
        }
        menu
    }

    fn menu(&self, window: HWND, x: i32, y: i32) {
        if self.menu_open.replace(true) {
            return;
        }
        let menu = self.build_menu();
        if menu.is_null() {
            self.menu_open.set(false);
            return;
        }
        let align = if unsafe { GetSystemMetrics(SM_MENUDROPALIGNMENT) } != 0 {
            TPM_RIGHTALIGN
        } else {
            TPM_LEFTALIGN
        };
        let item = unsafe {
            // Without the foreground, the menu stays open after a click elsewhere.
            SetForegroundWindow(window);
            let item = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | align,
                x,
                y,
                window,
                null(),
            );
            if IsWindow(window) != FALSE {
                PostMessageW(window, WM_NULL, 0, 0);
            }
            DestroyMenu(menu);
            item
        };
        self.menu_open.set(false);
        match item as usize {
            PLAY_PAUSE_ITEM => self.request(Request::PlayPause),
            NEXT_ITEM => self.request(Request::Next),
            PREVIOUS_ITEM => self.request(Request::Previous),
            SHOW_ITEM => self.request(Request::Show),
            QUIT_ITEM => self.request(Request::Quit),
            _ => {}
        }
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const State;
    if raw.is_null() {
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    // Keep State alive across TrackPopupMenuEx's nested modal loop even if NotificationIcon drops.
    let state = unsafe {
        Rc::increment_strong_count(raw);
        Rc::from_raw(raw)
    };
    match message {
        ICON_MESSAGE => match (lparam & 0xffff) as u32 {
            NIN_SELECT | KEY_SELECT => {
                // The mini player would otherwise keep the window that opens next from taking the focus.
                unsafe { SetForegroundWindow(window) };
                state.request(Request::Show);
            }
            WM_CONTEXTMENU => {
                // Version 4 puts the anchor's screen coordinates in wparam.
                let x = (wparam & 0xffff) as u16 as i16;
                let y = ((wparam >> 16) & 0xffff) as u16 as i16;
                state.menu(window, x.into(), y.into());
            }
            _ => {}
        },
        SHOW => state.request(Request::Show),
        // Closing the hidden window, as taskkill does, must not orphan the player.
        WM_CLOSE => state.request(Request::Quit),
        // A window without a size isn't told of a new DPI, but hears that the display changed.
        WM_DISPLAYCHANGE if state.size != size() => state.request(Request::Replace),
        message if message == state.taskbar_created && message != 0 => {
            // A restarted shell has forgotten the icon. After a DPI change it may not have.
            let shown =
                state.register() || unsafe { Shell_NotifyIconW(NIM_MODIFY, &state.data) } != FALSE;
            if !shown {
                state.request(Request::Replace);
            }
        }
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

/// Opens the window of a running, windowless app, as a second launch does.
pub fn show_running() -> bool {
    let window = unsafe { FindWindowW(CLASS, null()) };
    if window.is_null() {
        return false;
    }
    let mut process = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut process);
        // This launch may bring a window forward; let the running app do it instead.
        AllowSetForegroundWindow(process);
        PostMessageW(window, SHOW, 0, 0) != FALSE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW,
    };

    /// Writes past libtest's output capture, so CI logs show which case ran.
    fn log(case: &str) {
        use std::io::Write;
        let _ = writeln!(io::stderr(), "notification_area: {case}");
    }

    fn dispatch_pending() {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != FALSE
        {
            unsafe { DispatchMessageW(&message) };
        }
    }

    /// The real shell when this session has a taskbar; otherwise the fallback
    /// that makes closing the window quit.
    #[test]
    fn the_icon_reaches_the_player_until_it_is_removed() {
        let (requests, received) = async_channel::unbounded();
        let size = size();
        let pixels = vec![255; size as usize * size as usize * 4];
        let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd"), null()) };
        log(if taskbar.is_null() {
            "no taskbar in this session, so the icon must be refused"
        } else {
            "taskbar present, so the icon must work with the shell"
        });
        let icon = match NotificationIcon::add(size, &pixels, TrayControls::default(), requests) {
            Ok(icon) => icon,
            Err(error) => {
                assert!(
                    taskbar.is_null(),
                    "A session with a taskbar refused the icon: {error}"
                );
                assert!(
                    !show_running(),
                    "A refused icon left its window for a second launch"
                );
                return;
            }
        };

        assert!(show_running());
        dispatch_pending();
        assert_eq!(received.try_recv(), Ok(Request::Show));

        // A restarted shell has forgotten the icon, and it comes back.
        unsafe { Shell_NotifyIconW(NIM_DELETE, &icon.state.data) };
        unsafe { SendMessageW(icon.window, icon.state.taskbar_created, 0, 0) };
        assert!(received.try_recv().is_err());
        assert_ne!(
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon.state.data) },
            FALSE
        );

        // A shell that still shows the icon, as after a DPI change, keeps the player.
        unsafe { SendMessageW(icon.window, icon.state.taskbar_created, 0, 0) };
        assert!(received.try_recv().is_err());

        unsafe { SendMessageW(icon.window, WM_CLOSE, 0, 0) };
        assert_eq!(received.try_recv(), Ok(Request::Quit));

        drop(icon);
        assert!(!show_running());

        let size = size * 2;
        let pixels = vec![255; size as usize * size as usize * 4];
        let (requests, received) = async_channel::unbounded();
        let blurred =
            NotificationIcon::add(size, &pixels, TrayControls::default(), requests).unwrap();
        unsafe { SendMessageW(blurred.window, WM_DISPLAYCHANGE, 0, 0) };
        assert_eq!(
            received.try_recv(),
            Ok(Request::Replace),
            "The icon keeps the size it had before the display's scaling changed"
        );
    }

    #[test]
    fn the_context_menu_reflects_playback_state() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetMenuDefaultItem, GetMenuItemCount, GetMenuState, GetMenuStringW, MF_BYPOSITION,
        };

        let (requests, _) = async_channel::unbounded();
        let state = State {
            data: NOTIFYICONDATAW::default(),
            size: 16,
            taskbar_created: 0,
            controls: Cell::new(TrayControls {
                playing: true,
                can_play_pause: true,
                can_go_next: true,
                can_go_previous: false,
            }),
            menu_open: Cell::new(false),
            requests,
        };
        let inspect = |state: &State| -> Vec<(String, bool, bool)> {
            let menu = state.build_menu();
            assert!(!menu.is_null());
            assert_eq!(
                unsafe { GetMenuDefaultItem(menu, FALSE as u32, 0) },
                SHOW_ITEM as u32
            );
            let count = unsafe { GetMenuItemCount(menu) };
            let mut items = Vec::new();
            for index in 0..count {
                let flags = unsafe { GetMenuState(menu, index as u32, MF_BYPOSITION) };
                let separator = (flags & MF_SEPARATOR) != 0;
                let enabled = !separator && (flags & MF_GRAYED) == 0;
                let mut buffer = [0_u16; 64];
                let length = unsafe {
                    GetMenuStringW(
                        menu,
                        index as u32,
                        buffer.as_mut_ptr(),
                        buffer.len() as i32,
                        MF_BYPOSITION,
                    )
                };
                let label = String::from_utf16_lossy(&buffer[..length.max(0) as usize]);
                items.push((label, enabled, separator));
            }
            unsafe { DestroyMenu(menu) };
            items
        };

        assert_eq!(
            inspect(&state),
            [
                ("Pause".into(), true, false),
                ("Next".into(), true, false),
                ("Previous".into(), false, false),
                (String::new(), false, true),
                ("Show".into(), true, false),
                ("Quit".into(), true, false),
            ]
        );

        state.controls.set(TrayControls {
            playing: false,
            can_play_pause: true,
            can_go_next: false,
            can_go_previous: true,
        });
        assert_eq!(
            inspect(&state),
            [
                ("Play".into(), true, false),
                ("Next".into(), false, false),
                ("Previous".into(), true, false),
                (String::new(), false, true),
                ("Show".into(), true, false),
                ("Quit".into(), true, false),
            ]
        );
    }
}
