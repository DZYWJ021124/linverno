//! Native Windows system integration for L'inverno:
//! 1. **HWND Discovery, DWM Dark Frame & DirectComposition SwapChain Resync**: Keeps Windows 11
//!    DWM border chrome matched to Dark/Light theme and recovers GPUI SwapChain viewport sizes.
//! 2. **SMTC (System Media Transport Controls)**: Global hardware media keys, Bluetooth headphone
//!    controls, and Windows 10/11 taskbar/lock-screen media flyout (title, artist, album, cover art).
//! 3. **Single Instance + Named-Pipe IPC**: Prevents duplicate launches and forwards double-clicked
//!    or CLI audio files to the running primary window while restoring/focusing it.
//! 4. **Window Bounds Validation, Taskbar Progress & Thumbnail Controls (`ITaskbarList3`)**.
//! 5. **Optional Minimize to System Tray (`Shell_NotifyIconW`)** with left-click restore and
//!    localized right-click playback/exit menu.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MediaKeyCommand {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    Seek(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopAction {
    TogglePlay,
    Previous,
    Next,
    MinimizedToTray,
    RestoredFromTray,
    Quit,
}

#[derive(Clone, Debug)]
pub enum IpcEvent {
    Activate,
    OpenPaths(Vec<PathBuf>),
}

#[cfg(target_os = "windows")]
mod win {
    use super::{DesktopAction, IpcEvent, MediaKeyCommand};
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, OnceLock, mpsc};
    use std::thread;

    use windows::Foundation::{TimeSpan, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsTimelineProperties,
    };
    use windows::Storage::Streams::{
        DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, HWND,
        LPARAM, LRESULT, POINT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, HDC, HGDIOBJ, SelectObject,
    };
    use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_INBOUND, ReadFile};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
    use windows::Win32::UI::Shell::{
        ITaskbarList3, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW, Shell_NotifyIconW, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED,
        THB_FLAGS, THB_ICON, THB_TOOLTIP, THBF_ENABLED, THBN_CLICKED, THUMBBUTTON, TaskbarList,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetClientRect,
        GetCursorPos, HICON, ICONINFO, IsIconic, IsWindowVisible, MF_SEPARATOR, MF_STRING,
        PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow,
        SetMenuDefaultItem, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_COMMAND, WM_CONTEXTMENU,
        WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    };
    use windows::core::{BOOL, HSTRING, PCWSTR};

    const MUTEX_NAME: &str = "Local\\Linverno_SingleInstance_v1";

    fn ipc_pipe_name() -> String {
        let sid = hwnd_dwm::current_session_id();
        format!(r"\\.\pipe\Linverno_IPC_v1_s{sid}")
    }

    // Lightweight Win32 HWND discovery, DWM dark-mode sync & DirectComposition swapchain resync
    // (zero extra `windows` crate feature bloat; shares the native Win32 module cleanly).
    mod hwnd_dwm {
        use std::ffi::c_void;
        use std::ptr::null_mut;
        use std::sync::atomic::{AtomicIsize, Ordering};

        type RawHwnd = *mut c_void;
        type Bool = i32;
        type Dword = u32;
        type Wparam = usize;
        type Lparam = isize;

        const WM_SIZE: u32 = 0x0005;
        const SIZE_RESTORED: Wparam = 0;
        const SIZE_MAXIMIZED: Wparam = 2;
        const GW_OWNER: u32 = 4;
        const DWMWA_USE_IMMERSIVE_DARK_MODE: Dword = 20;

        static CACHED_MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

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
            fn ProcessIdToSessionId(dw_process_id: Dword, p_session_id: *mut Dword) -> Bool;
        }

        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetActiveWindow() -> RawHwnd;
            fn GetForegroundWindow() -> RawHwnd;
            fn GetWindow(hwnd: RawHwnd, cmd: u32) -> RawHwnd;
            fn GetClassNameW(hwnd: RawHwnd, lp_class_name: *mut u16, n_max_count: i32) -> i32;
            fn GetWindowThreadProcessId(hwnd: RawHwnd, pid: *mut Dword) -> Dword;
            fn IsWindow(hwnd: RawHwnd) -> Bool;
            fn IsWindowVisible(hwnd: RawHwnd) -> Bool;
            fn EnumWindows(
                cb: unsafe extern "system" fn(RawHwnd, Lparam) -> Bool,
                lparam: Lparam,
            ) -> Bool;
            fn GetClientRect(hwnd: RawHwnd, rect: *mut Rect) -> Bool;
            fn IsIconic(hwnd: RawHwnd) -> Bool;
            fn IsZoomed(hwnd: RawHwnd) -> Bool;
            fn PostMessageW(hwnd: RawHwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Bool;
            fn InvalidateRect(hwnd: RawHwnd, rect: *const Rect, erase: Bool) -> Bool;
        }

        #[link(name = "dwmapi")]
        unsafe extern "system" {
            fn DwmSetWindowAttribute(
                hwnd: RawHwnd,
                dw_attribute: Dword,
                pv_attribute: *const c_void,
                cb_attribute: Dword,
            ) -> i32;
        }

        pub fn current_session_id() -> u32 {
            let mut sid: Dword = 0;
            unsafe {
                let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
            }
            sid
        }

        /// Returns `true` strictly for the app's primary top-level GPUI window (including while
        /// minimized), rejecting owned child popups and Win32 `#32770` file dialogs (`rfd`).
        fn is_main_app_hwnd(hwnd: RawHwnd, my_pid: Dword) -> bool {
            if hwnd.is_null() {
                return false;
            }
            unsafe {
                if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 {
                    return false;
                }
                let mut pid: Dword = 0;
                GetWindowThreadProcessId(hwnd, &mut pid);
                if pid != my_pid {
                    return false;
                }
                if !GetWindow(hwnd, GW_OWNER).is_null() {
                    return false;
                }
                let mut cls = [0u16; 32];
                let n = GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32);
                if n == 6 {
                    // Reject standard Win32 dialog class `#32770` (e.g. rfd::FileDialog)
                    const DIALOG_CLS: [u16; 6] = [b'#' as u16, b'3' as u16, b'2' as u16, b'7' as u16, b'7' as u16, b'0' as u16];
                    if cls[..6] == DIALOG_CLS {
                        return false;
                    }
                }
                if IsIconic(hwnd) != 0 {
                    return true;
                }
                let mut rc = Rect::default();
                GetClientRect(hwnd, &mut rc) != 0
                    && (rc.right - rc.left) >= 200
                    && (rc.bottom - rc.top) >= 200
            }
        }

        struct FindState {
            pid: Dword,
            found: RawHwnd,
        }

        unsafe extern "system" fn enum_cb(hwnd: RawHwnd, lparam: Lparam) -> Bool {
            unsafe {
                let state = &mut *(lparam as *mut FindState);
                if is_main_app_hwnd(hwnd, state.pid) {
                    state.found = hwnd;
                    return 0;
                }
                1
            }
        }

        /// Validates an already-cached main HWND even while hidden (`SW_HIDE`) in the system tray.
        fn is_cached_main_hwnd_valid(hwnd: RawHwnd, my_pid: Dword) -> bool {
            if hwnd.is_null() {
                return false;
            }
            unsafe {
                if IsWindow(hwnd) == 0 {
                    return false;
                }
                let mut pid: Dword = 0;
                GetWindowThreadProcessId(hwnd, &mut pid);
                pid == my_pid && GetWindow(hwnd, GW_OWNER).is_null()
            }
        }

        fn find_app_hwnd() -> Option<RawHwnd> {
            unsafe {
                let my_pid = GetCurrentProcessId();
                let cached = CACHED_MAIN_HWND.load(Ordering::Relaxed) as RawHwnd;
                if is_cached_main_hwnd_valid(cached, my_pid) {
                    return Some(cached);
                }
                let active = GetActiveWindow();
                if is_main_app_hwnd(active, my_pid) {
                    CACHED_MAIN_HWND.store(active as isize, Ordering::Relaxed);
                    return Some(active);
                }
                let fg = GetForegroundWindow();
                if is_main_app_hwnd(fg, my_pid) {
                    CACHED_MAIN_HWND.store(fg as isize, Ordering::Relaxed);
                    return Some(fg);
                }
                let mut state = FindState {
                    pid: my_pid,
                    found: null_mut(),
                };
                EnumWindows(enum_cb, (&mut state as *mut FindState) as Lparam);
                if !state.found.is_null() {
                    CACHED_MAIN_HWND.store(state.found as isize, Ordering::Relaxed);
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

    pub use hwnd_dwm::{find_app_hwnd_raw, post_swapchain_sync, sync_dwm_dark_mode};

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub struct SingleInstanceGuard {
        _mutex_handle: HANDLE,
        pub rx: mpsc::Receiver<IpcEvent>,
        pub wake_flag: Arc<AtomicBool>,
    }

    // HANDLE is only owned by the main thread for lifetime duration.
    unsafe impl Send for SingleInstanceGuard {}

    impl Drop for SingleInstanceGuard {
        fn drop(&mut self) {
            if !self._mutex_handle.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self._mutex_handle);
                }
            }
        }
    }

    /// Attempts to become the primary L'inverno instance.
    /// - If another instance is running, forwards `forward_paths` over the Named Pipe and returns `Ok(None)`
    ///   (caller should exit immediately).
    /// - If this is the primary instance, starts the background IPC listener thread and returns `Ok(Some(guard))`.
    pub fn try_acquire_single_instance(
        forward_paths: &[PathBuf],
    ) -> Result<Option<SingleInstanceGuard>, ()> {
        let wide_mutex = to_wide_null(MUTEX_NAME);
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(wide_mutex.as_ptr())) };
        let Ok(handle) = handle else {
            return Err(());
        };
        let last_err = unsafe { GetLastError() };
        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            if forward_to_primary(forward_paths) {
                return Ok(None);
            }
            // Primary pipe unreachable (stale exit): allow launch without guard
            return Err(());
        }

        let (tx, rx) = mpsc::channel::<IpcEvent>();
        let wake_flag = Arc::new(AtomicBool::new(false));
        let wake_bg = wake_flag.clone();
        thread::Builder::new()
            .name("linverno-ipc".into())
            .spawn(move || ipc_pipe_server(tx, wake_bg))
            .ok();

        Ok(Some(SingleInstanceGuard {
            _mutex_handle: handle,
            rx,
            wake_flag,
        }))
    }

    fn forward_to_primary(paths: &[PathBuf]) -> bool {
        let pipe_name = ipc_pipe_name();
        // Retry briefly in case the primary is currently resetting its pipe instance
        for _ in 0..8 {
            if let Ok(mut f) = OpenOptions::new().write(true).open(&pipe_name) {
                let mut payload = String::from("ACTIVATE\n");
                for p in paths {
                    let abs = std::path::absolute(p).unwrap_or_else(|_| p.clone());
                    payload.push_str("PATH\t");
                    payload.push_str(&abs.to_string_lossy());
                    payload.push('\n');
                }
                if f.write_all(payload.as_bytes()).is_ok() {
                    let _ = f.flush();
                    return true;
                }
            }
            thread::sleep(std::time::Duration::from_millis(60));
        }
        false
    }

    fn ipc_pipe_server(tx: mpsc::Sender<IpcEvent>, wake_flag: Arc<AtomicBool>) {
        let wide_pipe = to_wide_null(&ipc_pipe_name());
        loop {
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide_pipe.as_ptr()),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    4,
                    4096,
                    16384,
                    0,
                    None,
                )
            };
            if pipe.is_invalid() {
                thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }

            let connected = unsafe {
                match ConnectNamedPipe(pipe, None) {
                    Ok(()) => true,
                    Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
                }
            };

            if connected {
                let mut data = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let mut read_n = 0u32;
                    let ok = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&mut read_n), None) };
                    if ok.is_err() || read_n == 0 {
                        break;
                    }
                    data.extend_from_slice(&chunk[..read_n as usize]);
                    if data.len() > 1024 * 1024 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&data);
                let mut paths = Vec::new();
                let mut activate = false;
                for line in text.lines() {
                    if line == "ACTIVATE" {
                        activate = true;
                    } else if let Some(rest) = line.strip_prefix("PATH\t") {
                        let p = PathBuf::from(rest.trim());
                        if p.exists() {
                            paths.push(p);
                        }
                    }
                }
                if !paths.is_empty() {
                    if tx.send(IpcEvent::OpenPaths(paths)).is_err() {
                        unsafe {
                            let _ = DisconnectNamedPipe(pipe);
                            let _ = CloseHandle(pipe);
                        }
                        break;
                    }
                    wake_flag.store(true, Ordering::Release);
                } else if activate {
                    if tx.send(IpcEvent::Activate).is_err() {
                        unsafe {
                            let _ = DisconnectNamedPipe(pipe);
                            let _ = CloseHandle(pipe);
                        }
                        break;
                    }
                    wake_flag.store(true, Ordering::Release);
                }
                unsafe {
                    let _ = DisconnectNamedPipe(pipe);
                }
            }

            unsafe {
                let _ = CloseHandle(pipe);
            }
        }
    }

    /// Restores (from system tray or minimized taskbar state) and brings the app window to foreground.
    pub fn restore_and_focus_window() {
        let Some(raw) = find_app_hwnd_raw() else {
            return;
        };
        let hwnd = HWND(raw as *mut c_void);
        if let Some(shared) = active_subclass_shared() {
            if shared.in_tray.swap(false, Ordering::AcqRel) {
                remove_tray_icon(hwnd);
                shared.needs_reinit_thumbbar.store(true, Ordering::Release);
                let _ = shared.tx.send(DesktopAction::RestoredFromTray);
                shared.wake_flag.store(true, Ordering::Release);
            }
        }
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// Native Windows 10/11 System Media Transport Controls bridge.
    pub struct SmtcBridge {
        smtc: Option<SystemMediaTransportControls>,
        token: Option<i64>,
        seek_token: Option<i64>,
        pub rx: mpsc::Receiver<MediaKeyCommand>,
        tx: mpsc::Sender<MediaKeyCommand>,
        pub wake_flag: Arc<AtomicBool>,
        last_status: Option<i32>,
        last_meta_key: String,
    }

    impl SmtcBridge {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            Self {
                smtc: None,
                token: None,
                seek_token: None,
                rx,
                tx,
                wake_flag: Arc::new(AtomicBool::new(false)),
                last_status: None,
                last_meta_key: String::new(),
            }
        }

        /// Lazily binds SMTC to the app HWND once the GPUI window is created.
        pub fn try_attach(&mut self) {
            if self.smtc.is_some() {
                return;
            }
            let Some(raw) = find_app_hwnd_raw() else {
                return;
            };
            let hwnd = HWND(raw as *mut c_void);
            let Ok(interop) = windows::core::factory::<
                SystemMediaTransportControls,
                ISystemMediaTransportControlsInterop,
            >() else {
                return;
            };
            let Ok(smtc): windows::core::Result<SystemMediaTransportControls> =
                (unsafe { interop.GetForWindow(hwnd) })
            else {
                return;
            };

            let _ = smtc.SetIsEnabled(true);
            let _ = smtc.SetIsPlayEnabled(true);
            let _ = smtc.SetIsPauseEnabled(true);
            let _ = smtc.SetIsStopEnabled(true);
            let _ = smtc.SetIsNextEnabled(true);
            let _ = smtc.SetIsPreviousEnabled(true);
            let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Stopped);

            let tx = self.tx.clone();
            let wake = self.wake_flag.clone();
            let handler = TypedEventHandler::new(
                move |_sender: windows::core::Ref<SystemMediaTransportControls>,
                      args: windows::core::Ref<
                    SystemMediaTransportControlsButtonPressedEventArgs,
                >| {
                    if let Some(ev) = args.as_ref() {
                        if let Ok(btn) = ev.Button() {
                            let cmd = match btn {
                                SystemMediaTransportControlsButton::Play => {
                                    Some(MediaKeyCommand::Play)
                                }
                                SystemMediaTransportControlsButton::Pause => {
                                    Some(MediaKeyCommand::Pause)
                                }
                                SystemMediaTransportControlsButton::Stop => {
                                    Some(MediaKeyCommand::Stop)
                                }
                                SystemMediaTransportControlsButton::Next => {
                                    Some(MediaKeyCommand::Next)
                                }
                                SystemMediaTransportControlsButton::Previous => {
                                    Some(MediaKeyCommand::Previous)
                                }
                                _ => None,
                            };
                            if let Some(c) = cmd {
                                if tx.send(c).is_ok() {
                                    wake.store(true, Ordering::Release);
                                }
                            }
                        }
                    }
                    Ok(())
                },
            );
            if let Ok(tok) = smtc.ButtonPressed(&handler) {
                self.token = Some(tok);
            }

            let tx_seek = self.tx.clone();
            let wake_seek = self.wake_flag.clone();
            let seek_handler = TypedEventHandler::new(
                move |_sender: windows::core::Ref<SystemMediaTransportControls>,
                      args: windows::core::Ref<PlaybackPositionChangeRequestedEventArgs>| {
                    if let Some(ev) = args.as_ref() {
                        if let Ok(ts) = ev.RequestedPlaybackPosition() {
                            let secs = (ts.Duration.max(0) as f64) / 10_000_000.0;
                            if tx_seek.send(MediaKeyCommand::Seek(secs)).is_ok() {
                                wake_seek.store(true, Ordering::Release);
                            }
                        }
                    }
                    Ok(())
                },
            );
            if let Ok(stok) = smtc.PlaybackPositionChangeRequested(&seek_handler) {
                self.seek_token = Some(stok);
            }

            self.smtc = Some(smtc);
        }

        pub fn update_timeline(&mut self, pos_secs: f32, dur_secs: f32) {
            if self.smtc.is_none() {
                self.try_attach();
            }
            let Some(ref smtc) = self.smtc else { return };
            let dur = dur_secs.max(0.0) as f64;
            let pos = (pos_secs.max(0.0) as f64).min(dur);
            let dur_ticks = (dur * 10_000_000.0).round() as i64;
            let pos_ticks = (pos * 10_000_000.0).round() as i64;
            if let Ok(props) = SystemMediaTransportControlsTimelineProperties::new() {
                let _ = props.SetStartTime(TimeSpan { Duration: 0 });
                let _ = props.SetMinSeekTime(TimeSpan { Duration: 0 });
                let _ = props.SetEndTime(TimeSpan { Duration: dur_ticks });
                let _ = props.SetMaxSeekTime(TimeSpan { Duration: dur_ticks });
                let _ = props.SetPosition(TimeSpan { Duration: pos_ticks });
                let _ = smtc.UpdateTimelineProperties(&props);
            }
        }

        pub fn update_status(&mut self, is_loaded: bool, is_playing: bool, is_stopped: bool) {
            if self.smtc.is_none() {
                self.try_attach();
            }
            let Some(ref smtc) = self.smtc else { return };
            let status = if !is_loaded || is_stopped {
                MediaPlaybackStatus::Stopped
            } else if is_playing {
                MediaPlaybackStatus::Playing
            } else {
                MediaPlaybackStatus::Paused
            };
            if self.last_status != Some(status.0) {
                let _ = smtc.SetPlaybackStatus(status);
                self.last_status = Some(status.0);
            }
        }

        pub fn update_metadata(
            &mut self,
            title: &str,
            artist: &str,
            album: &str,
            cover_bytes: Option<&[u8]>,
        ) {
            if self.smtc.is_none() {
                self.try_attach();
            }
            let Some(ref smtc) = self.smtc else { return };
            let has_cover = cover_bytes.map(|b| b.len()).unwrap_or(0);
            let key = format!("{title}\0{artist}\0{album}\0{has_cover}");
            if key == self.last_meta_key {
                return;
            }
            self.last_meta_key = key;

            let Ok(updater) = smtc.DisplayUpdater() else {
                return;
            };
            let _ = updater.SetType(MediaPlaybackType::Music);
            if let Ok(props) = updater.MusicProperties() {
                let _ = props.SetTitle(&HSTRING::from(title));
                let _ = props.SetArtist(&HSTRING::from(artist));
                let _ = props.SetAlbumTitle(&HSTRING::from(album));
            }
            if let Some(bytes) = cover_bytes {
                if !bytes.is_empty() {
                    if let Ok(stream) = InMemoryRandomAccessStream::new() {
                        if let Ok(writer) = DataWriter::CreateDataWriter(&stream) {
                            if writer.WriteBytes(bytes).is_ok() {
                                if let Ok(op) = writer.StoreAsync() {
                                    let _ = op.join();
                                }
                                if let Ok(fl) = writer.FlushAsync() {
                                    let _ = fl.join();
                                }
                                let _ = writer.DetachStream();
                                let _ = stream.Seek(0);
                                if let Ok(thumb) =
                                    RandomAccessStreamReference::CreateFromStream(&stream)
                                {
                                    let _ = updater.SetThumbnail(&thumb);
                                }
                            }
                        }
                    }
                }
            } else {
                let _ = updater.SetThumbnail(None);
            }
            let _ = updater.Update();
        }
    }

    impl Drop for SmtcBridge {
        fn drop(&mut self) {
            if let Some(ref smtc) = self.smtc {
                if let Some(tok) = self.token.take() {
                    let _ = smtc.RemoveButtonPressed(tok);
                }
                if let Some(stok) = self.seek_token.take() {
                    let _ = smtc.RemovePlaybackPositionChangeRequested(stok);
                }
                let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
                let _ = smtc.SetIsEnabled(false);
            }
        }
    }

    // ── Windows Taskbar Thumbnail Playback Buttons + System Tray Subclass Bridge ──

    const SUBCLASS_ID: usize = 0x4C49_4E56; // "LINV"
    const TRAY_ICON_UID: u32 = 1;
    const THUMB_ID_PREV: u32 = 1001;
    const THUMB_ID_PLAY_PAUSE: u32 = 1002;
    const THUMB_ID_NEXT: u32 = 1003;
    const MENU_ID_SHOW: u32 = 2001;
    const MENU_ID_PLAY_PAUSE: u32 = 2002;
    const MENU_ID_PREV: u32 = 2003;
    const MENU_ID_NEXT: u32 = 2004;
    const MENU_ID_QUIT: u32 = 2005;
    const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 102;

    static APP_ICO_RAW: &[u8] = include_bytes!("../assets/app.ico");

    type SubclassProc = unsafe extern "system" fn(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        uidsubclass: usize,
        dwrefdata: usize,
    ) -> LRESULT;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(hwnd: HWND, hdc_blt: HDC, n_flags: u32) -> BOOL;
    }

    const PW_CLIENTONLY_AND_RENDERFULLCONTENT: u32 = 0x0000_0003;

    /// Exact 3-pass separable sliding-window box blur on an opaque BGRA buffer (`A = 255`).
    /// Three passes with radius `r` approximate a smooth optical Gaussian blur with clamped edges
    /// (zero border vignetting, exact constant preservation, < 1 ms at ~340×220).
    fn box_blur_bgra_3pass(buf: &mut [u8], w: usize, h: usize, radius: usize) {
        if w < 2 || h < 2 || radius == 0 || buf.len() < w * h * 4 {
            return;
        }
        let d = (radius * 2 + 1) as u32;
        let half_d = d / 2;
        let mut tmp = vec![0_u8; w * h * 4];

        for _ in 0..3 {
            // Horizontal pass: buf -> tmp
            for y in 0..h {
                let row = y * w;
                let p0 = row * 4;
                let mut sb = buf[p0] as u32 * (radius as u32 + 1);
                let mut sg = buf[p0 + 1] as u32 * (radius as u32 + 1);
                let mut sr = buf[p0 + 2] as u32 * (radius as u32 + 1);
                for k in 1..=radius {
                    let pi = (row + k.min(w - 1)) * 4;
                    sb += buf[pi] as u32;
                    sg += buf[pi + 1] as u32;
                    sr += buf[pi + 2] as u32;
                }
                for x in 0..w {
                    let oi = (row + x) * 4;
                    tmp[oi] = ((sb + half_d) / d) as u8;
                    tmp[oi + 1] = ((sg + half_d) / d) as u8;
                    tmp[oi + 2] = ((sr + half_d) / d) as u8;
                    tmp[oi + 3] = 255;

                    let add_x = (x + radius + 1).min(w - 1);
                    let sub_x = x.saturating_sub(radius);
                    let ai = (row + add_x) * 4;
                    let si = (row + sub_x) * 4;
                    sb = sb + buf[ai] as u32 - buf[si] as u32;
                    sg = sg + buf[ai + 1] as u32 - buf[si + 1] as u32;
                    sr = sr + buf[ai + 2] as u32 - buf[si + 2] as u32;
                }
            }

            // Vertical pass: tmp -> buf
            for x in 0..w {
                let p0 = x * 4;
                let mut sb = tmp[p0] as u32 * (radius as u32 + 1);
                let mut sg = tmp[p0 + 1] as u32 * (radius as u32 + 1);
                let mut sr = tmp[p0 + 2] as u32 * (radius as u32 + 1);
                for k in 1..=radius {
                    let pi = (k.min(h - 1) * w + x) * 4;
                    sb += tmp[pi] as u32;
                    sg += tmp[pi + 1] as u32;
                    sr += tmp[pi + 2] as u32;
                }
                for y in 0..h {
                    let oi = (y * w + x) * 4;
                    buf[oi] = ((sb + half_d) / d) as u8;
                    buf[oi + 1] = ((sg + half_d) / d) as u8;
                    buf[oi + 2] = ((sr + half_d) / d) as u8;
                    buf[oi + 3] = 255;

                    let add_y = (y + radius + 1).min(h - 1);
                    let sub_y = y.saturating_sub(radius);
                    let ai = (add_y * w + x) * 4;
                    let si = (sub_y * w + x) * 4;
                    sb = sb + tmp[ai] as u32 - tmp[si] as u32;
                    sg = sg + tmp[ai + 1] as u32 - tmp[si + 1] as u32;
                    sr = sr + tmp[ai + 2] as u32 - tmp[si + 2] as u32;
                }
            }
        }
    }

    /// Captures L'inverno's own DirectComposition client surface via Win32 `PrintWindow`
    /// (`PW_CLIENTONLY | PW_RENDERFULLCONTENT`, unaffected by overlapping File Explorer windows),
    /// area-downsamples to ~360 px on the long edge, and applies a 3-pass separable Gaussian blur.
    /// Must be called from a background thread (never directly inside a GPUI window event callback).
    pub fn capture_blurred_window_bgra() -> Option<(u32, u32, Vec<u8>)> {
        let raw = find_app_hwnd_raw()?;
        let hwnd = HWND(raw as *mut c_void);
        let mut rc = RECT::default();
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return None;
            }
            GetClientRect(hwnd, &mut rc).ok()?;
        }
        let sw = (rc.right - rc.left) as usize;
        let sh = (rc.bottom - rc.top) as usize;
        if sw < 64 || sh < 64 || sw > 8192 || sh > 8192 {
            return None;
        }

        let (dw, dh, mut downsampled, total_energy) = unsafe {
            let mem_dc = CreateCompatibleDC(None);
            if mem_dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: sw as i32,
                    biHeight: -(sh as i32), // top-down BGRA DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
            else {
                let _ = DeleteDC(mem_dc);
                return None;
            };
            if bits_ptr.is_null() {
                let _ = DeleteObject(HGDIOBJ(hbm.0));
                let _ = DeleteDC(mem_dc);
                return None;
            }
            let prev = SelectObject(mem_dc, HGDIOBJ(hbm.0));
            let ok = PrintWindow(hwnd, mem_dc, PW_CLIENTONLY_AND_RENDERFULLCONTENT).as_bool();

            let result = if ok {
                let src = std::slice::from_raw_parts(bits_ptr as *const u8, sw * sh * 4);
                // Trim outer 3px DWM frame / rounded-corner fringe before downsampling.
                let margin = 3_usize.min(sw / 16).min(sh / 16);
                let cw = (sw - margin * 2).max(16);
                let ch = (sh - margin * 2).max(16);
                // Keep long edge strictly > 512 (`DEDICATED_TEXTURE_THRESHOLD` in gpui-pre-d3d11)
                // so D3D11 assigns a dedicated CLAMP_TO_EDGE GPU texture with ZERO shared-atlas
                // half-texel transparent gutter bleed along the 4 window edges.
                const TARGET_LONG: usize = 544;
                let (dw, dh) = if cw >= ch {
                    let dw = TARGET_LONG;
                    let dh = ((ch as f32 * dw as f32) / cw as f32)
                        .round()
                        .max(32.0) as usize;
                    (dw, dh)
                } else {
                    let dh = TARGET_LONG;
                    let dw = ((cw as f32 * dh as f32) / ch as f32)
                        .round()
                        .max(32.0) as usize;
                    (dw, dh)
                };
                let mut out = vec![0_u8; dw * dh * 4];
                let mut energy = 0_u64;

                for dy in 0..dh {
                    let y0 = margin + (dy * ch) / dh;
                    let y1 = (margin + ((dy + 1) * ch) / dh)
                        .min(margin + ch)
                        .max(y0 + 1);
                    for dx in 0..dw {
                        let x0 = margin + (dx * cw) / dw;
                        let x1 = (margin + ((dx + 1) * cw) / dw)
                            .min(margin + cw)
                            .max(x0 + 1);
                        let mut sb = 0_u64;
                        let mut sg = 0_u64;
                        let mut sr = 0_u64;
                        let mut cnt = 0_u64;
                        for sy in y0..y1 {
                            let row = sy * sw;
                            for sx in x0..x1 {
                                let si = (row + sx) * 4;
                                sb += src[si] as u64;
                                sg += src[si + 1] as u64;
                                sr += src[si + 2] as u64;
                                cnt += 1;
                            }
                        }
                        let b = (sb / cnt) as u8;
                        let g = (sg / cnt) as u8;
                        let r = (sr / cnt) as u8;
                        let oi = (dy * dw + dx) * 4;
                        out[oi] = b;
                        out[oi + 1] = g;
                        out[oi + 2] = r;
                        out[oi + 3] = 255;
                        energy += b as u64 + g as u64 + r as u64;
                    }
                }
                Some((dw, dh, out, energy))
            } else {
                None
            };

            let _ = SelectObject(mem_dc, prev);
            let _ = DeleteObject(HGDIOBJ(hbm.0));
            let _ = DeleteDC(mem_dc);
            result?
        };

        // Guard against blank/black capture on unexpected graphics driver states
        if total_energy < (dw * dh) as u64 {
            return None;
        }
        box_blur_bgra_3pass(&mut downsampled, dw, dh, 12);
        Some((dw as u32, dh as u32, downsampled))
    }

    #[link(name = "comctl32")]
    unsafe extern "system" {
        fn SetWindowSubclass(
            hwnd: HWND,
            pfn_subclass: SubclassProc,
            uid_subclass: usize,
            dw_ref_data: usize,
        ) -> BOOL;
        fn DefSubclassProc(hwnd: HWND, umsg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
        fn RemoveWindowSubclass(
            hwnd: HWND,
            pfn_subclass: SubclassProc,
            uid_subclass: usize,
        ) -> BOOL;
    }

    struct SubclassShared {
        tx: mpsc::Sender<DesktopAction>,
        wake_flag: Arc<AtomicBool>,
        minimize_to_tray: AtomicBool,
        in_tray: AtomicBool,
        is_playing: AtomicBool,
        is_zh: AtomicBool,
        needs_reinit_thumbbar: AtomicBool,
        taskbar_btn_created_msg: AtomicU32,
        taskbar_created_msg: AtomicU32,
        tray_icon_raw: AtomicIsize,
        tray_tooltip: Mutex<String>,
    }

    static SUBCLASS_STATE: OnceLock<Mutex<Option<Arc<SubclassShared>>>> = OnceLock::new();

    fn subclass_slot() -> &'static Mutex<Option<Arc<SubclassShared>>> {
        SUBCLASS_STATE.get_or_init(|| Mutex::new(None))
    }

    fn active_subclass_shared() -> Option<Arc<SubclassShared>> {
        subclass_slot().lock().ok().and_then(|g| g.clone())
    }

    fn copy_wide_fixed<const N: usize>(s: &str, dst: &mut [u16; N]) {
        dst.fill(0);
        if N == 0 {
            return;
        }
        for (i, u) in s.encode_utf16().take(N - 1).enumerate() {
            dst[i] = u;
        }
    }

    fn create_argb_icon(w: u32, h: u32, bgra: &[u8]) -> Option<HICON> {
        if w == 0 || h == 0 || bgra.len() < (w * h * 4) as usize {
            return None;
        }
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let hbm_color =
                CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok()?;
            if bits_ptr.is_null() {
                let _ = DeleteObject(HGDIOBJ(hbm_color.0));
                return None;
            }
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, (w * h * 4) as usize);
            let mask_stride = (w.div_ceil(16) * 2) as usize;
            let mask_bits = vec![0_u8; mask_stride * h as usize];
            let hbm_mask = CreateBitmap(
                w as i32,
                h as i32,
                1,
                1,
                Some(mask_bits.as_ptr() as *const c_void),
            );
            let info = ICONINFO {
                fIcon: BOOL(1),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let icon = CreateIconIndirect(&info).ok();
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
            let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
            icon
        }
    }

    /// Creates a crisp 32×32 alpha-blended tray icon directly from our embedded `assets/app.ico`.
    fn build_tray_hicon() -> Option<HICON> {
        if APP_ICO_RAW.len() < 6 {
            return None;
        }
        let count = u16::from_le_bytes([APP_ICO_RAW[4], APP_ICO_RAW[5]]) as usize;
        let mut best: Option<(u32, &[u8])> = None;
        for i in 0..count {
            let base = 6 + i * 16;
            if base + 16 > APP_ICO_RAW.len() {
                break;
            }
            let w = if APP_ICO_RAW[base] == 0 {
                256_u32
            } else {
                APP_ICO_RAW[base] as u32
            };
            let h = if APP_ICO_RAW[base + 1] == 0 {
                256_u32
            } else {
                APP_ICO_RAW[base + 1] as u32
            };
            let sz = u32::from_le_bytes(APP_ICO_RAW[base + 8..base + 12].try_into().ok()?) as usize;
            let off =
                u32::from_le_bytes(APP_ICO_RAW[base + 12..base + 16].try_into().ok()?) as usize;
            if off + sz <= APP_ICO_RAW.len() && sz >= 8 && &APP_ICO_RAW[off..off + 4] == b"\x89PNG"
            {
                let area = w * h;
                if best.as_ref().is_none_or(|(b, _)| area > *b) {
                    best = Some((area, &APP_ICO_RAW[off..off + sz]));
                }
            }
        }
        let png = best?.1;
        let img = image::load_from_memory(png).ok()?;
        let resized = img.resize_exact(32, 32, image::imageops::FilterType::Lanczos3);
        let mut bgra = resized.to_rgba8();
        for p in bgra.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        create_argb_icon(32, 32, &bgra)
    }

    #[derive(Clone, Copy)]
    enum GlyphKind {
        Prev,
        Play,
        Pause,
        Next,
    }

    /// Renders a clean 24×24 antialiased white glyph with subtle dark halo so taskbar thumbnail
    /// transport buttons remain crisp over both dark and light Windows 11 taskbar themes.
    fn build_thumb_glyph_icon(kind: GlyphKind) -> Option<HICON> {
        const S: usize = 24;
        let mut alpha = [0.0_f32; S * S];
        let in_shape = |x: f32, y: f32| -> bool {
            match kind {
                GlyphKind::Play => {
                    if !(7.0..=18.5).contains(&x) || !(5.0..=19.0).contains(&y) {
                        return false;
                    }
                    let t = (x - 7.0) / 11.5;
                    let half = 7.0 * (1.0 - t);
                    (y - 12.0).abs() <= half
                }
                GlyphKind::Pause => {
                    (5.5..=18.5).contains(&y)
                        && ((6.5..=10.2).contains(&x) || (13.8..=17.5).contains(&x))
                }
                GlyphKind::Prev => {
                    let bar = (5.0..=7.8).contains(&x) && (5.5..=18.5).contains(&y);
                    let tri = (8.4..=18.4).contains(&x)
                        && (5.5..=18.5).contains(&y)
                        && {
                            let t = (18.4 - x) / 10.0;
                            let half = 6.5 * (1.0 - t);
                            (y - 12.0).abs() <= half
                        };
                    bar || tri
                }
                GlyphKind::Next => {
                    let bar = (16.2..=19.0).contains(&x) && (5.5..=18.5).contains(&y);
                    let tri = (5.6..=15.6).contains(&x)
                        && (5.5..=18.5).contains(&y)
                        && {
                            let t = (x - 5.6) / 10.0;
                            let half = 6.5 * (1.0 - t);
                            (y - 12.0).abs() <= half
                        };
                    bar || tri
                }
            }
        };

        // 4×4 supersampling for clean crisp diagonal edges
        for py in 0..S {
            for px in 0..S {
                let mut hits = 0_u32;
                for sy in 0..4 {
                    for sx in 0..4 {
                        let fx = px as f32 + (sx as f32 + 0.5) * 0.25;
                        let fy = py as f32 + (sy as f32 + 0.5) * 0.25;
                        if in_shape(fx, fy) {
                            hits += 1;
                        }
                    }
                }
                alpha[py * S + px] = hits as f32 / 16.0;
            }
        }

        let mut bgra = vec![0_u8; S * S * 4];
        for py in 0..S {
            for px in 0..S {
                let a = alpha[py * S + px];
                let mut halo = 0.0_f32;
                if a < 1.0 {
                    for dy in -1_isize..=1 {
                        for dx in -1_isize..=1 {
                            let nx = px as isize + dx;
                            let ny = py as isize + dy;
                            if (0..S as isize).contains(&nx) && (0..S as isize).contains(&ny) {
                                halo = halo.max(alpha[ny as usize * S + nx as usize]);
                            }
                        }
                    }
                }
                let idx = (py * S + px) * 4;
                if a > 0.001 {
                    let fg = (a * 255.0).round().clamp(0.0, 255.0) as u8;
                    let halo_a = (halo * 0.42).max(a);
                    let out_a = (halo_a * 255.0).round().clamp(0.0, 255.0) as u8;
                    let c = ((fg as f32 / halo_a.max(0.001)).clamp(0.0, 255.0)) as u8;
                    bgra[idx] = c;
                    bgra[idx + 1] = c;
                    bgra[idx + 2] = c;
                    bgra[idx + 3] = out_a;
                } else if halo > 0.05 {
                    bgra[idx] = 16;
                    bgra[idx + 1] = 24;
                    bgra[idx + 2] = 36;
                    bgra[idx + 3] = (halo * 105.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        create_argb_icon(S as u32, S as u32, &bgra)
    }

    fn build_tray_nid(hwnd: HWND, shared: &SubclassShared) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY_CALLBACK,
            hIcon: HICON(shared.tray_icon_raw.load(Ordering::Relaxed) as *mut c_void),
            ..Default::default()
        };
        let tip = shared
            .tray_tooltip
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "L'inverno".to_string());
        copy_wide_fixed(&tip, &mut nid.szTip);
        nid
    }

    fn add_tray_icon(hwnd: HWND, shared: &SubclassShared) -> bool {
        let nid = build_tray_nid(hwnd, shared);
        unsafe {
            if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                return true;
            }
            Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool()
        }
    }

    fn modify_tray_tooltip(hwnd: HWND, shared: &SubclassShared) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        let tip = shared
            .tray_tooltip
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "L'inverno".to_string());
        copy_wide_fixed(&tip, &mut nid.szTip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    fn hide_window_to_tray(hwnd: HWND, shared: &SubclassShared) -> bool {
        if shared.in_tray.swap(true, Ordering::AcqRel) {
            return true;
        }
        if !add_tray_icon(hwnd, shared) {
            shared.in_tray.store(false, Ordering::Release);
            return false;
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        let _ = shared.tx.send(DesktopAction::MinimizedToTray);
        shared.wake_flag.store(true, Ordering::Release);
        true
    }

    fn restore_window_from_tray(hwnd: HWND, shared: &SubclassShared) {
        if shared.in_tray.swap(false, Ordering::AcqRel) {
            remove_tray_icon(hwnd);
        }
        shared.needs_reinit_thumbbar.store(true, Ordering::Release);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        let _ = shared.tx.send(DesktopAction::RestoredFromTray);
        shared.wake_flag.store(true, Ordering::Release);
    }

    fn show_tray_context_menu(hwnd: HWND, shared: &SubclassShared) {
        let zh = shared.is_zh.load(Ordering::Relaxed);
        let playing = shared.is_playing.load(Ordering::Relaxed);
        let lbl_show = if zh { "显示 L'inverno" } else { "Show L'inverno" };
        let lbl_pp = match (zh, playing) {
            (true, true) => "暂停",
            (true, false) => "播放",
            (false, true) => "Pause",
            (false, false) => "Play",
        };
        let lbl_prev = if zh { "上一曲" } else { "Previous Track" };
        let lbl_next = if zh { "下一曲" } else { "Next Track" };
        let lbl_quit = if zh { "退出 L'inverno" } else { "Exit L'inverno" };

        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return;
            };
            let w_show = to_wide_null(lbl_show);
            let w_pp = to_wide_null(lbl_pp);
            let w_prev = to_wide_null(lbl_prev);
            let w_next = to_wide_null(lbl_next);
            let w_quit = to_wide_null(lbl_quit);

            let _ = AppendMenuW(hmenu, MF_STRING, MENU_ID_SHOW as usize, PCWSTR(w_show.as_ptr()));
            let _ = SetMenuDefaultItem(hmenu, MENU_ID_SHOW, 0);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_PLAY_PAUSE as usize,
                PCWSTR(w_pp.as_ptr()),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_PREV as usize,
                PCWSTR(w_prev.as_ptr()),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_NEXT as usize,
                PCWSTR(w_next.as_ptr()),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                MENU_ID_QUIT as usize,
                PCWSTR(w_quit.as_ptr()),
            );

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(
                hmenu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
                pt.x,
                pt.y,
                None,
                hwnd,
                None,
            )
            .0 as u32;
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            match chosen {
                MENU_ID_SHOW => restore_window_from_tray(hwnd, shared),
                MENU_ID_PLAY_PAUSE => {
                    let _ = shared.tx.send(DesktopAction::TogglePlay);
                    shared.wake_flag.store(true, Ordering::Release);
                }
                MENU_ID_PREV => {
                    let _ = shared.tx.send(DesktopAction::Previous);
                    shared.wake_flag.store(true, Ordering::Release);
                }
                MENU_ID_NEXT => {
                    let _ = shared.tx.send(DesktopAction::Next);
                    shared.wake_flag.store(true, Ordering::Release);
                }
                MENU_ID_QUIT => {
                    if shared.in_tray.swap(false, Ordering::AcqRel) {
                        remove_tray_icon(hwnd);
                    }
                    let _ = shared.tx.send(DesktopAction::Quit);
                    shared.wake_flag.store(true, Ordering::Release);
                }
                _ => {}
            }
        }
    }

    unsafe extern "system" fn taskbar_tray_subclass_proc(
        hwnd: HWND,
        umsg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _uidsubclass: usize,
        _dwrefdata: usize,
    ) -> LRESULT {
        if let Some(shared) = active_subclass_shared() {
            let tb_btn_msg = shared.taskbar_btn_created_msg.load(Ordering::Relaxed);
            let tb_msg = shared.taskbar_created_msg.load(Ordering::Relaxed);
            if (tb_btn_msg != 0 && umsg == tb_btn_msg) || (tb_msg != 0 && umsg == tb_msg) {
                shared.needs_reinit_thumbbar.store(true, Ordering::Release);
                if shared.in_tray.load(Ordering::Acquire) {
                    let _ = add_tray_icon(hwnd, &shared);
                }
                shared.wake_flag.store(true, Ordering::Release);
            } else {
                match umsg {
                    WM_COMMAND => {
                        let hi = ((wparam.0 >> 16) & 0xFFFF) as u32;
                        let lo = (wparam.0 & 0xFFFF) as u32;
                        if hi == THBN_CLICKED {
                            let act = match lo {
                                THUMB_ID_PREV => Some(DesktopAction::Previous),
                                THUMB_ID_PLAY_PAUSE => Some(DesktopAction::TogglePlay),
                                THUMB_ID_NEXT => Some(DesktopAction::Next),
                                _ => None,
                            };
                            if let Some(a) = act {
                                let _ = shared.tx.send(a);
                                shared.wake_flag.store(true, Ordering::Release);
                                return LRESULT(0);
                            }
                        }
                    }
                    WM_APP_TRAY_CALLBACK => {
                        let ev = (lparam.0 & 0xFFFF) as u32;
                        if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                            restore_window_from_tray(hwnd, &shared);
                            return LRESULT(0);
                        } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                            show_tray_context_menu(hwnd, &shared);
                            return LRESULT(0);
                        }
                    }
                    _ => {}
                }
            }
        }
        unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) }
    }

    /// Native Windows Taskbar progress, thumbnail hover playback buttons (`ITaskbarList3`),
    /// and optional minimize-to-system-tray controller (`Shell_NotifyIconW`).
    pub struct TaskbarProgress {
        taskbar: Option<ITaskbarList3>,
        hwnd_raw: Option<isize>,
        subclass_installed: bool,
        thumbbar_added: bool,
        last_state: i32,
        last_permille: u64,
        last_thumb_playing: Option<bool>,
        last_thumb_zh: Option<bool>,
        icon_prev: Option<HICON>,
        icon_play: Option<HICON>,
        icon_pause: Option<HICON>,
        icon_next: Option<HICON>,
        icon_tray: Option<HICON>,
        shared: Arc<SubclassShared>,
        pub rx: mpsc::Receiver<DesktopAction>,
        pub wake_flag: Arc<AtomicBool>,
    }

    impl TaskbarProgress {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            let wake_flag = Arc::new(AtomicBool::new(false));
            let tb_btn_msg_w = to_wide_null("TaskbarButtonCreated");
            let tb_btn_msg = unsafe { RegisterWindowMessageW(PCWSTR(tb_btn_msg_w.as_ptr())) };
            let tb_msg_w = to_wide_null("TaskbarCreated");
            let tb_msg = unsafe { RegisterWindowMessageW(PCWSTR(tb_msg_w.as_ptr())) };
            let shared = Arc::new(SubclassShared {
                tx,
                wake_flag: wake_flag.clone(),
                minimize_to_tray: AtomicBool::new(false),
                in_tray: AtomicBool::new(false),
                is_playing: AtomicBool::new(false),
                is_zh: AtomicBool::new(false),
                needs_reinit_thumbbar: AtomicBool::new(false),
                taskbar_btn_created_msg: AtomicU32::new(tb_btn_msg),
                taskbar_created_msg: AtomicU32::new(tb_msg),
                tray_icon_raw: AtomicIsize::new(0),
                tray_tooltip: Mutex::new("L'inverno".to_string()),
            });
            Self {
                taskbar: None,
                hwnd_raw: None,
                subclass_installed: false,
                thumbbar_added: false,
                last_state: -1,
                last_permille: u64::MAX,
                last_thumb_playing: None,
                last_thumb_zh: None,
                icon_prev: None,
                icon_play: None,
                icon_pause: None,
                icon_next: None,
                icon_tray: None,
                shared,
                rx,
                wake_flag,
            }
        }

        pub fn set_minimize_to_tray(&mut self, enabled: bool) {
            self.shared
                .minimize_to_tray
                .store(enabled, Ordering::Release);
            if !enabled && self.shared.in_tray.load(Ordering::Acquire) {
                if let Some(raw) = self.hwnd_raw {
                    restore_window_from_tray(HWND(raw as *mut c_void), &self.shared);
                }
            }
        }

        /// Hides the primary app window into the Windows System Tray with a live notification
        /// icon. Returns `true` only if the tray icon was registered cleanly so the window can
        /// never become unreachable.
        pub fn hide_to_tray(&mut self) -> bool {
            let _ = self.ensure_init();
            let Some(raw) = self.hwnd_raw else {
                return false;
            };
            if !self.subclass_installed {
                return false;
            }
            hide_window_to_tray(HWND(raw as *mut c_void), &self.shared)
        }

        pub fn set_language(&mut self, is_zh: bool) {
            self.shared.is_zh.store(is_zh, Ordering::Relaxed);
            if self.thumbbar_added && self.last_thumb_zh != Some(is_zh) {
                let playing = self.shared.is_playing.load(Ordering::Relaxed);
                self.sync_thumbbar_buttons(playing);
            }
        }

        pub fn update_tray_tooltip(&mut self, text: &str) {
            if let Ok(mut g) = self.shared.tray_tooltip.lock() {
                if *g == text {
                    return;
                }
                *g = text.to_string();
            }
            if self.shared.in_tray.load(Ordering::Acquire) {
                if let Some(raw) = self.hwnd_raw {
                    modify_tray_tooltip(HWND(raw as *mut c_void), &self.shared);
                }
            }
        }

        fn ensure_icons(&mut self) {
            if self.icon_prev.is_none() {
                self.icon_prev = build_thumb_glyph_icon(GlyphKind::Prev);
                self.icon_play = build_thumb_glyph_icon(GlyphKind::Play);
                self.icon_pause = build_thumb_glyph_icon(GlyphKind::Pause);
                self.icon_next = build_thumb_glyph_icon(GlyphKind::Next);
                self.icon_tray = build_tray_hicon();
                if let Some(ic) = self.icon_tray {
                    self.shared
                        .tray_icon_raw
                        .store(ic.0 as isize, Ordering::Relaxed);
                }
            }
        }

        fn ensure_init(&mut self) -> bool {
            if self.hwnd_raw.is_none() {
                self.hwnd_raw = find_app_hwnd_raw();
            }
            let Some(raw) = self.hwnd_raw else {
                return false;
            };
            let hwnd = HWND(raw as *mut c_void);
            self.ensure_icons();

            if !self.subclass_installed {
                if let Ok(mut g) = subclass_slot().lock() {
                    *g = Some(self.shared.clone());
                }
                let ok = unsafe {
                    SetWindowSubclass(hwnd, taskbar_tray_subclass_proc, SUBCLASS_ID, 0).as_bool()
                };
                self.subclass_installed = ok;
            }

            if self.taskbar.is_none() {
                let Ok(tb) = (unsafe {
                    CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
                }) else {
                    return false;
                };
                if unsafe { tb.HrInit() }.is_err() {
                    return false;
                }
                self.taskbar = Some(tb);
            }

            if self
                .shared
                .needs_reinit_thumbbar
                .swap(false, Ordering::AcqRel)
            {
                self.thumbbar_added = false;
                self.last_thumb_playing = None;
                self.last_state = -1;
                self.last_permille = u64::MAX;
            }
            if !self.thumbbar_added {
                let playing = self.shared.is_playing.load(Ordering::Relaxed);
                self.sync_thumbbar_buttons(playing);
            }
            self.taskbar.is_some()
        }

        pub fn try_attach(&mut self) {
            let _ = self.ensure_init();
        }

        fn build_thumb_buttons(&self, playing: bool, zh: bool) -> [THUMBBUTTON; 3] {
            let tip_prev = if zh { "上一曲" } else { "Previous" };
            let tip_pp = match (zh, playing) {
                (true, true) => "暂停",
                (true, false) => "播放",
                (false, true) => "Pause",
                (false, false) => "Play",
            };
            let tip_next = if zh { "下一曲" } else { "Next" };

            let make_btn = |id: u32, icon: Option<HICON>, tip: &str| {
                let mut b = THUMBBUTTON {
                    dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
                    iId: id,
                    iBitmap: 0,
                    hIcon: icon.unwrap_or_default(),
                    szTip: [0; 260],
                    dwFlags: THBF_ENABLED,
                };
                copy_wide_fixed(tip, &mut b.szTip);
                b
            };

            let pp_icon = if playing {
                self.icon_pause
            } else {
                self.icon_play
            };
            [
                make_btn(THUMB_ID_PREV, self.icon_prev, tip_prev),
                make_btn(THUMB_ID_PLAY_PAUSE, pp_icon, tip_pp),
                make_btn(THUMB_ID_NEXT, self.icon_next, tip_next),
            ]
        }

        fn sync_thumbbar_buttons(&mut self, playing: bool) {
            let (Some(tb), Some(raw)) = (self.taskbar.as_ref(), self.hwnd_raw) else {
                return;
            };
            let zh = self.shared.is_zh.load(Ordering::Relaxed);
            let hwnd = HWND(raw as *mut c_void);
            let buttons = self.build_thumb_buttons(playing, zh);
            let ok = if !self.thumbbar_added {
                unsafe { tb.ThumbBarAddButtons(hwnd, &buttons).is_ok() }
            } else {
                unsafe { tb.ThumbBarUpdateButtons(hwnd, &buttons).is_ok() }
            };
            if ok {
                self.thumbbar_added = true;
                self.last_thumb_playing = Some(playing);
                self.last_thumb_zh = Some(zh);
            }
        }

        pub fn update(
            &mut self,
            is_loaded: bool,
            is_playing: bool,
            is_stopped: bool,
            pos_secs: f32,
            dur_secs: f32,
        ) {
            let effective_playing = is_loaded && is_playing && !is_stopped;
            self.shared
                .is_playing
                .store(effective_playing, Ordering::Relaxed);

            let zh = self.shared.is_zh.load(Ordering::Relaxed);
            let thumb_dirty = !self.thumbbar_added
                || self.shared.needs_reinit_thumbbar.load(Ordering::Acquire)
                || self.last_thumb_playing != Some(effective_playing)
                || self.last_thumb_zh != Some(zh);

            let last_state = self.last_state;
            let last_permille = self.last_permille;
            let (flag, permille) =
                if !is_loaded || is_stopped || !dur_secs.is_finite() || dur_secs <= 0.1 {
                    (TBPF_NOPROGRESS, 0_u64)
                } else {
                    let pos = if pos_secs.is_finite() { pos_secs } else { 0.0 };
                    let ratio = (pos / dur_secs).clamp(0.0, 1.0);
                    let p = (ratio * 1000.0).round() as u64;
                    if is_playing {
                        (TBPF_NORMAL, p)
                    } else {
                        (TBPF_PAUSED, p)
                    }
                };
            let prog_dirty =
                last_state != flag.0 || (flag != TBPF_NOPROGRESS && last_permille != permille);
            if !thumb_dirty && !prog_dirty {
                return;
            }
            if !self.ensure_init() {
                return;
            }
            if thumb_dirty {
                self.sync_thumbbar_buttons(effective_playing);
            }
            if !prog_dirty {
                return;
            }
            let (Some(tb), Some(raw)) = (self.taskbar.as_ref(), self.hwnd_raw) else {
                return;
            };
            let hwnd = HWND(raw as *mut c_void);
            let mut new_state = last_state;
            let mut new_permille = last_permille;
            if last_state != flag.0 {
                unsafe {
                    let _ = tb.SetProgressState(hwnd, flag);
                }
                new_state = flag.0;
                if flag == TBPF_NOPROGRESS {
                    new_permille = u64::MAX;
                    self.last_state = new_state;
                    self.last_permille = new_permille;
                    return;
                }
            }
            if flag != TBPF_NOPROGRESS && last_permille != permille {
                unsafe {
                    let _ = tb.SetProgressValue(hwnd, permille, 1000);
                }
                new_permille = permille;
            }
            self.last_state = new_state;
            self.last_permille = new_permille;
        }
    }

    impl Drop for TaskbarProgress {
        fn drop(&mut self) {
            if let Some(raw) = self.hwnd_raw {
                let hwnd = HWND(raw as *mut c_void);
                if self.shared.in_tray.swap(false, Ordering::AcqRel) {
                    remove_tray_icon(hwnd);
                }
                if let Some(ref tb) = self.taskbar {
                    unsafe {
                        let _ = tb.SetProgressState(hwnd, TBPF_NOPROGRESS);
                    }
                }
                if self.subclass_installed {
                    if let Ok(mut g) = subclass_slot().lock() {
                        *g = None;
                    }
                    unsafe {
                        let _ = RemoveWindowSubclass(hwnd, taskbar_tray_subclass_proc, SUBCLASS_ID);
                    }
                }
            }
            for icon in [
                self.icon_prev.take(),
                self.icon_play.take(),
                self.icon_pause.take(),
                self.icon_next.take(),
                self.icon_tray.take(),
            ]
            .into_iter()
            .flatten()
            {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{
            GlyphKind, box_blur_bgra_3pass, build_thumb_glyph_icon, build_tray_hicon,
            copy_wide_fixed,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

        #[test]
        fn box_blur_bgra_3pass_preserves_constants_and_softens_edges() {
            // 1. Constant solid color stays exact with alpha = 255 (no edge darkening)
            let mut solid = vec![0_u8; 32 * 24 * 4];
            for px in solid.chunks_exact_mut(4) {
                px.copy_from_slice(&[42, 128, 211, 255]);
            }
            box_blur_bgra_3pass(&mut solid, 32, 24, 4);
            for px in solid.chunks_exact(4) {
                assert_eq!(px, &[42, 128, 211, 255]);
            }

            // 2. Step edge softens smoothly across the seam
            let mut step = vec![0_u8; 32 * 16 * 4];
            for y in 0..16 {
                for x in 0..32 {
                    let v = if x < 16 { 20 } else { 220 };
                    let i = (y * 32 + x) * 4;
                    step[i..i + 4].copy_from_slice(&[v, v, v, 255]);
                }
            }
            box_blur_bgra_3pass(&mut step, 32, 16, 4);
            let mid_left = step[(8 * 32 + 15) * 4];
            let mid_right = step[(8 * 32 + 16) * 4];
            assert!(mid_left > 60 && mid_left < 140, "mid_left={mid_left}");
            assert!(mid_right > 100 && mid_right < 180, "mid_right={mid_right}");
            assert!(mid_right > mid_left);
        }

        #[test]
        fn win32_tray_and_thumbbar_icons_build_cleanly() {
            let mut buf = [0u16; 8];
            copy_wide_fixed("L'inverno — Test", &mut buf);
            assert_eq!(buf[7], 0);
            assert_eq!(String::from_utf16_lossy(&buf[..7]), "L'inver");

            let tray = build_tray_hicon().expect("tray HICON from embedded app.ico");
            unsafe {
                let _ = DestroyIcon(tray);
            }
            for kind in [
                GlyphKind::Prev,
                GlyphKind::Play,
                GlyphKind::Pause,
                GlyphKind::Next,
            ] {
                let h = build_thumb_glyph_icon(kind).expect("thumbbar glyph HICON");
                unsafe {
                    let _ = DestroyIcon(h);
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use win::{
    SingleInstanceGuard, SmtcBridge, TaskbarProgress, capture_blurred_window_bgra,
    post_swapchain_sync, restore_and_focus_window, sync_dwm_dark_mode, try_acquire_single_instance,
};

#[cfg(not(target_os = "windows"))]
mod fallback {
    use super::{DesktopAction, IpcEvent, MediaKeyCommand};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, mpsc};

    pub struct SingleInstanceGuard {
        pub rx: mpsc::Receiver<IpcEvent>,
        pub wake_flag: Arc<AtomicBool>,
    }

    pub fn try_acquire_single_instance(
        _forward_paths: &[PathBuf],
    ) -> Result<Option<SingleInstanceGuard>, ()> {
        let (_tx, rx) = mpsc::channel();
        Ok(Some(SingleInstanceGuard {
            rx,
            wake_flag: Arc::new(AtomicBool::new(false)),
        }))
    }

    pub fn restore_and_focus_window() {}

    pub fn capture_blurred_window_bgra() -> Option<(u32, u32, Vec<u8>)> {
        None
    }

    pub fn sync_dwm_dark_mode(_dark: bool) {}

    pub fn post_swapchain_sync(_dark: bool, _force_recreate: bool) -> u8 {
        0
    }

    pub struct SmtcBridge {
        pub rx: mpsc::Receiver<MediaKeyCommand>,
        pub wake_flag: Arc<AtomicBool>,
    }

    impl SmtcBridge {
        pub fn new() -> Self {
            let (_tx, rx) = mpsc::channel();
            Self {
                rx,
                wake_flag: Arc::new(AtomicBool::new(false)),
            }
        }
        pub fn try_attach(&mut self) {}
        pub fn update_status(&mut self, _is_loaded: bool, _is_playing: bool, _is_stopped: bool) {}
        pub fn update_timeline(&mut self, _pos_secs: f32, _dur_secs: f32) {}
        pub fn update_metadata(
            &mut self,
            _title: &str,
            _artist: &str,
            _album: &str,
            _cover_bytes: Option<&[u8]>,
        ) {
        }
    }

    pub struct TaskbarProgress {
        pub rx: mpsc::Receiver<DesktopAction>,
        pub wake_flag: Arc<AtomicBool>,
    }

    impl TaskbarProgress {
        pub fn new() -> Self {
            let (_tx, rx) = mpsc::channel();
            Self {
                rx,
                wake_flag: Arc::new(AtomicBool::new(false)),
            }
        }
        pub fn try_attach(&mut self) {}
        pub fn set_minimize_to_tray(&mut self, _enabled: bool) {}
        pub fn hide_to_tray(&mut self) -> bool {
            false
        }
        pub fn set_language(&mut self, _is_zh: bool) {}
        pub fn update_tray_tooltip(&mut self, _text: &str) {}
        pub fn update(
            &mut self,
            _is_loaded: bool,
            _is_playing: bool,
            _is_stopped: bool,
            _pos_secs: f32,
            _dur_secs: f32,
        ) {
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub use fallback::{
    SingleInstanceGuard, SmtcBridge, TaskbarProgress, capture_blurred_window_bgra,
    post_swapchain_sync, restore_and_focus_window, sync_dwm_dark_mode, try_acquire_single_instance,
};
