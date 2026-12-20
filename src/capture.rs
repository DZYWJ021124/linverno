//! Lightweight Win32 client-area snapshot helper for true radial theme-reveal transitions.
//! Uses non-reentrant `BitBlt` from the DWM desktop DC (`GetDC(NULL)`) at the window's exact
//! `ClientToScreen` coordinates, so it never sends `WM_PAINT`/`WM_PRINT` back into GPUI's WndProc
//! and captures the exact composited DirectX 11 frame in ~1-2 ms.

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    type Hwnd = *mut c_void;
    type Hdc = *mut c_void;
    type Hbitmap = *mut c_void;
    type Hgdiobj = *mut c_void;
    type Bool = i32;
    type Dword = u32;
    type Wparam = usize;
    type Lparam = isize;

    const BI_RGB: Dword = 0;
    const DIB_RGB_COLORS: Dword = 0;
    const SRCCOPY: Dword = 0x00CC_0020;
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

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: Dword,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: Dword,
        bi_size_image: Dword,
        bi_x_pels_per_meter: i32,
        bi_y_pels_per_meter: i32,
        bi_clr_used: Dword,
        bi_clr_important: Dword,
    }

    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [Dword; 1],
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
        fn ClientToScreen(hwnd: Hwnd, pt: *mut Point) -> Bool;
        fn GetDC(hwnd: Hwnd) -> Hdc;
        fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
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

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: Hdc) -> Hdc;
        fn DeleteDC(hdc: Hdc) -> Bool;
        fn CreateDIBSection(
            hdc: Hdc,
            pbmi: *const BitmapInfo,
            usage: Dword,
            ppv_bits: *mut *mut c_void,
            h_section: *mut c_void,
            offset: Dword,
        ) -> Hbitmap;
        fn SelectObject(hdc: Hdc, h: Hgdiobj) -> Hgdiobj;
        fn DeleteObject(ho: Hgdiobj) -> Bool;
        fn BitBlt(
            hdc_dst: Hdc,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            hdc_src: Hdc,
            x1: i32,
            y1: i32,
            rop: Dword,
        ) -> Bool;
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

    /// Captures the active L'inverno window client area from the DWM desktop DC as a top-down
    /// BGRA buffer (`alpha = 255`). Completely non-reentrant (never invokes `WndProc`).
    pub fn capture_client_bgra() -> Option<(u32, u32, Vec<u8>)> {
        let hwnd = find_app_hwnd()?;

        unsafe {
            let mut cli_rc = Rect::default();
            let mut cli_org = Point { x: 0, y: 0 };

            if GetClientRect(hwnd, &mut cli_rc) == 0 || ClientToScreen(hwnd, &mut cli_org) == 0 {
                return None;
            }

            let cli_w = (cli_rc.right - cli_rc.left).max(0) as u32;
            let cli_h = (cli_rc.bottom - cli_rc.top).max(0) as u32;
            if cli_w == 0 || cli_h == 0 || cli_w > 8192 || cli_h > 8192 {
                return None;
            }

            let screen_dc = GetDC(null_mut());
            if screen_dc.is_null() {
                return None;
            }

            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }

            let bmi = BitmapInfo {
                bmi_header: BitmapInfoHeader {
                    bi_size: std::mem::size_of::<BitmapInfoHeader>() as Dword,
                    bi_width: cli_w as i32,
                    bi_height: -(cli_h as i32), // top-down DIB
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };

            let mut bits_ptr: *mut c_void = null_mut();
            let hbmp = CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                null_mut(),
                0,
            );
            if hbmp.is_null() || bits_ptr.is_null() {
                DeleteDC(mem_dc);
                ReleaseDC(null_mut(), screen_dc);
                return None;
            }

            let old_obj = SelectObject(mem_dc, hbmp);
            let ok = BitBlt(
                mem_dc,
                0,
                0,
                cli_w as i32,
                cli_h as i32,
                screen_dc,
                cli_org.x,
                cli_org.y,
                SRCCOPY,
            );

            let result = if ok != 0 {
                let total_bytes = (cli_w as usize) * (cli_h as usize) * 4;
                let src = std::slice::from_raw_parts(bits_ptr as *const u8, total_bytes);
                let mut out = src.to_vec();

                // Force opaque alpha (desktop BitBlt leaves A=0 on some GPUs/DWM)
                for px in out.chunks_exact_mut(4) {
                    px[3] = 255;
                }

                // Always keep exact 1:1 native physical resolution up to 4K (4096x4096) so the
                // old-theme snapshot matches the live HiDPI GPUI rendering pixel-for-pixel.
                if cli_w > 4096 || cli_h > 4096 {
                    Some(downsample_2x(cli_w, cli_h, &out))
                } else {
                    Some((cli_w, cli_h, out))
                }
            } else {
                None
            };

            SelectObject(mem_dc, old_obj);
            DeleteObject(hbmp);
            DeleteDC(mem_dc);
            ReleaseDC(null_mut(), screen_dc);

            result
        }
    }

    fn downsample_2x(w: u32, h: u32, src: &[u8]) -> (u32, u32, Vec<u8>) {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let mut dst = vec![0u8; (nw as usize) * (nh as usize) * 4];
        let s_stride = (w as usize) * 4;
        for y in 0..nh as usize {
            let sy = y * 2;
            let r0 = sy * s_stride;
            let r1 = (sy + 1).min(h as usize - 1) * s_stride;
            for x in 0..nw as usize {
                let sx = x * 2;
                let c0 = sx * 4;
                let c1 = (sx + 1).min(w as usize - 1) * 4;
                let d = (y * nw as usize + x) * 4;
                for ch in 0..3 {
                    let sum = src[r0 + c0 + ch] as u32
                        + src[r0 + c1 + ch] as u32
                        + src[r1 + c0 + ch] as u32
                        + src[r1 + c1 + ch] as u32;
                    dst[d + ch] = ((sum + 2) >> 2) as u8;
                }
                dst[d + 3] = 255;
            }
        }
        (nw, nh, dst)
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
    /// (`restore_from_minimized`) or OS Dark/Light theme transitions (`WM_SETTINGCHANGE`) can leave
    /// the D3D11 SwapChain & viewport stuck at a stale size while `WS_EX_NOREDIRECTIONBITMAP`
    /// exposes desktop wallpaper in the uncovered right/bottom strips.
    ///
    /// Returns the exact count of synthetic `WM_SIZE` messages posted (0, 1, or 2) so callers can
    /// suppress re-triggering on those synthetic `bounds_changed` callbacks.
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
                // Posting (cli_w - 1, cli_h) immediately followed by (cli_w, cli_h) forces
                // D3D11Renderer::try_resize to bypass its early-out and run SwapChain::ResizeBuffers
                // + recreate_resources back-to-back BEFORE Win32 paints WM_PAINT (zero flicker).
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
pub use win::{capture_client_bgra, find_app_hwnd_raw, post_swapchain_sync, sync_dwm_dark_mode};

#[cfg(not(target_os = "windows"))]
pub fn find_app_hwnd_raw() -> Option<isize> {
    None
}

#[cfg(not(target_os = "windows"))]
pub fn capture_client_bgra() -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(not(target_os = "windows"))]
pub fn sync_dwm_dark_mode(_dark: bool) {}

#[cfg(not(target_os = "windows"))]
pub fn post_swapchain_sync(_dark: bool, _force_recreate: bool) -> u8 {
    0
}
