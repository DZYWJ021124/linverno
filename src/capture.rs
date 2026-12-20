//! Lightweight Win32 HWND discovery, DWM dark-mode synchronization, and DirectComposition
//! swapchain resync helper for GPUI on Windows 10/11.

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    type Hwnd = *mut c_void;
    type Bool = i32;
    type Dword = u32;
    type Wparam = usize;
    type Lparam = isize;

    const WM_SIZE: u32 = 0x0005;
    const SIZE_RESTORED: Wparam = 0;
    const SIZE_MAXIMIZED: Wparam = 2;
    const DWMWA_USE_IMMERSIVE_DARK_MODE: Dword = 20;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> Dword;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetActiveWindow() -> Hwnd;
        fn GetForegroundWindow() -> Hwnd;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut Dword) -> Dword;
        fn IsWindowVisible(hwnd: Hwnd) -> Bool;
        fn EnumWindows(
            cb: unsafe extern "system" fn(Hwnd, Lparam) -> Bool,
            lparam: Lparam,
        ) -> Bool;
        fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> Bool;
        fn IsIconic(hwnd: Hwnd) -> Bool;
        fn IsZoomed(hwnd: Hwnd) -> Bool;
        fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Bool;
        fn InvalidateRect(hwnd: Hwnd, rect: *const Rect, erase: Bool) -> Bool;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: Hwnd,
            dw_attribute: Dword,
            pv_attribute: *const c_void,
            cb_attribute: Dword,
        ) -> i32;
    }

    struct FindState {
        pid: Dword,
        found: Hwnd,
    }

    unsafe extern "system" fn enum_cb(hwnd: Hwnd, lparam: Lparam) -> Bool {
        unsafe {
            let state = &mut *(lparam as *mut FindState);
            if IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let mut pid: Dword = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == state.pid {
                let mut rc = Rect::default();
                if GetClientRect(hwnd, &mut rc) != 0
                    && (rc.right - rc.left) >= 200
                    && (rc.bottom - rc.top) >= 200
                {
                    state.found = hwnd;
                    return 0;
                }
            }
            1
        }
    }

    fn owns_hwnd(hwnd: Hwnd, my_pid: Dword) -> bool {
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            let mut pid: Dword = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            pid == my_pid && IsWindowVisible(hwnd) != 0
        }
    }

    fn find_app_hwnd() -> Option<Hwnd> {
        unsafe {
            let my_pid = GetCurrentProcessId();
            let active = GetActiveWindow();
            if owns_hwnd(active, my_pid) {
                return Some(active);
            }
            let fg = GetForegroundWindow();
            if owns_hwnd(fg, my_pid) {
                return Some(fg);
            }
            let mut state = FindState {
                pid: my_pid,
                found: null_mut(),
            };
            EnumWindows(enum_cb, (&mut state as *mut FindState) as Lparam);
            if !state.found.is_null() {
                Some(state.found)
            } else {
                None
            }
        }
    }

    pub fn find_app_hwnd_raw() -> Option<isize> {
        find_app_hwnd().map(|h| h as isize)
    }

    /// Syncs the Windows 11 DWM frame attribute (`DWMWA_USE_IMMERSIVE_DARK_MODE`) to match
    /// L'inverno's own Dark/Light theme.
    pub fn sync_dwm_dark_mode(dark: bool) {
        let Some(hwnd) = find_app_hwnd() else {
            return;
        };
        let enabled: Bool = if dark { 1 } else { 0 };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&enabled as *const Bool).cast(),
                std::mem::size_of::<Bool>() as Dword,
            );
        }
    }

    /// Works around a GPUI Windows DirectComposition bug where `WM_SIZE` after minimize/restore
    /// or OS Dark/Light theme transitions (`WM_SETTINGCHANGE`) can leave the D3D11 SwapChain &
    /// viewport stuck at a stale size.
    pub fn post_swapchain_sync(dark: bool, force_recreate: bool) -> u8 {
        let Some(hwnd) = find_app_hwnd() else {
            return 0;
        };
        unsafe {
            let enabled: Bool = if dark { 1 } else { 0 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&enabled as *const Bool).cast(),
                std::mem::size_of::<Bool>() as Dword,
            );

            if IsIconic(hwnd) != 0 {
                return 0;
            }

            let mut cli_rc = Rect::default();
            if GetClientRect(hwnd, &mut cli_rc) == 0 {
                return 0;
            }
            let cli_w = (cli_rc.right - cli_rc.left).max(0) as u32;
            let cli_h = (cli_rc.bottom - cli_rc.top).max(0) as u32;
            if cli_w < 4 || cli_h < 4 || cli_w > 16384 || cli_h > 16384 {
                return 0;
            }

            let size_type = if IsZoomed(hwnd) != 0 {
                SIZE_MAXIMIZED
            } else {
                SIZE_RESTORED
            };
            let pack = |w: u32, h: u32| -> Lparam {
                (((h & 0xFFFF) as isize) << 16) | ((w & 0xFFFF) as isize)
            };

            let mut posted = 0u8;
            if force_recreate {
                if PostMessageW(hwnd, WM_SIZE, size_type, pack(cli_w - 1, cli_h)) != 0 {
                    posted += 1;
                }
            }
            if PostMessageW(hwnd, WM_SIZE, size_type, pack(cli_w, cli_h)) != 0 {
                posted += 1;
            }
            let _ = InvalidateRect(hwnd, null_mut(), 0);
            posted
        }
    }
}

#[cfg(target_os = "windows")]
pub use win::{find_app_hwnd_raw, post_swapchain_sync, sync_dwm_dark_mode};

#[cfg(not(target_os = "windows"))]
pub fn find_app_hwnd_raw() -> Option<isize> {
    None
}

#[cfg(not(target_os = "windows"))]
pub fn sync_dwm_dark_mode(_dark: bool) {}

#[cfg(not(target_os = "windows"))]
pub fn post_swapchain_sync(_dark: bool, _force_recreate: bool) -> u8 {
    0
}
