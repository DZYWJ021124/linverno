//! Native Windows system integration for L'inverno:
//! 1. **HWND Discovery, DWM Dark Frame & DirectComposition SwapChain Resync**: Keeps Windows 11
//!    DWM border chrome matched to Dark/Light theme and recovers GPUI SwapChain viewport sizes.
//! 2. **SMTC (System Media Transport Controls)**: Global hardware media keys, Bluetooth headphone
//!    controls, and Windows 10/11 taskbar/lock-screen media flyout (title, artist, album, cover art).
//! 3. **Single Instance + Named-Pipe IPC**: Prevents duplicate launches and forwards double-clicked
//!    or CLI audio files to the running primary window while restoring/focusing it.
//! 4. **Window Bounds Validation & Taskbar Progress (`ITaskbarList3`)**.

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

#[derive(Clone, Debug)]
pub enum IpcEvent {
    Activate,
    OpenPaths(Vec<PathBuf>),
}

#[cfg(target_os = "windows")]
mod win {
    use super::{IpcEvent, MediaKeyCommand};
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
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
        ITaskbarList3, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::{HSTRING, PCWSTR};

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

        fn find_app_hwnd() -> Option<RawHwnd> {
            unsafe {
                let my_pid = GetCurrentProcessId();
                let cached = CACHED_MAIN_HWND.load(Ordering::Relaxed) as RawHwnd;
                if is_main_app_hwnd(cached, my_pid) {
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

    /// Restores (if minimized) and brings the app window to the foreground.
    pub fn restore_and_focus_window() {
        let Some(raw) = find_app_hwnd_raw() else {
            return;
        };
        let hwnd = HWND(raw as *mut c_void);
        unsafe {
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

    /// Native Windows Taskbar playback progress indicator (`ITaskbarList3`).
    pub struct TaskbarProgress {
        taskbar: Option<ITaskbarList3>,
        hwnd_raw: Option<isize>,
        last_state: i32,
        last_permille: u64,
    }

    impl TaskbarProgress {
        pub fn new() -> Self {
            Self {
                taskbar: None,
                hwnd_raw: None,
                last_state: -1,
                last_permille: u64::MAX,
            }
        }

        fn ensure_init(&mut self) -> bool {
            if self.hwnd_raw.is_none() {
                self.hwnd_raw = find_app_hwnd_raw();
            }
            if self.hwnd_raw.is_none() {
                return false;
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
            self.taskbar.is_some()
        }

        pub fn update(
            &mut self,
            is_loaded: bool,
            is_playing: bool,
            is_stopped: bool,
            pos_secs: f32,
            dur_secs: f32,
        ) {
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
            if last_state == flag.0 && (flag == TBPF_NOPROGRESS || last_permille == permille) {
                return;
            }
            if !self.ensure_init() {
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
            if let (Some(tb), Some(raw)) = (&self.taskbar, self.hwnd_raw) {
                unsafe {
                    let _ = tb.SetProgressState(HWND(raw as *mut c_void), TBPF_NOPROGRESS);
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use win::{
    SingleInstanceGuard, SmtcBridge, TaskbarProgress, post_swapchain_sync,
    restore_and_focus_window, sync_dwm_dark_mode, try_acquire_single_instance,
};

#[cfg(not(target_os = "windows"))]
mod fallback {
    use super::{IpcEvent, MediaKeyCommand};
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

    pub struct TaskbarProgress;

    impl TaskbarProgress {
        pub fn new() -> Self {
            Self
        }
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
    SingleInstanceGuard, SmtcBridge, TaskbarProgress, post_swapchain_sync,
    restore_and_focus_window, sync_dwm_dark_mode, try_acquire_single_instance,
};
