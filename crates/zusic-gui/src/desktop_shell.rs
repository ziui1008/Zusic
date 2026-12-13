//! Native Windows desktop shell integration:
//! - System Tray icon (`Shell_NotifyIconW`) + native right-click context menu
//! - Global media hotkeys (`RegisterHotKey` / `WM_HOTKEY`)
//! - Windows SMTC (`souvlaki::MediaControls`) for physical media keys, volume flyout, and lock screen
//!
//! All three run on ONE dedicated hidden top-level Win32 message-loop thread (`GetMessageW`),
//! consuming 0% CPU while idle and waking `egui` immediately via `Context::request_repaint()`.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopCommand {
    ShowMainWindow,
    TogglePlayPause,
    Play,
    Pause,
    Stop,
    Prev,
    Next,
    SeekToMs(u64),
    ToggleFavorite,
    ToggleDesktopLyrics,
    ToggleDesktopLyricsLock,
    QuitApp,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesktopShellStatus {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: Option<String>,
    pub duration_ms: Option<u64>,
    pub position_ms: u64,
    pub is_playing: bool,
    pub is_paused: bool,
    pub desktop_lyrics_open: bool,
    pub desktop_lyrics_locked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopShellConfig {
    pub enable_tray: bool,
    pub enable_hotkeys: bool,
    pub enable_smtc: bool,
}

impl Default for DesktopShellConfig {
    fn default() -> Self {
        Self {
            enable_tray: true,
            enable_hotkeys: true,
            enable_smtc: true,
        }
    }
}

/// Cross-platform handle to the native desktop integration thread (no-op on non-Windows or headless tests).
pub struct DesktopShellBridge {
    cmd_rx: Receiver<DesktopCommand>,
    #[cfg(windows)]
    inner: Option<win32::Win32ShellHandle>,
}

/// Optional synchronous command interceptor invoked on the Win32 shell thread.
/// Returning `true` consumes the command immediately (e.g. when the main window is hidden to tray);
/// returning `false` queues it for `GuiApp::update()` and wakes `egui`.
pub type CommandInterceptor = Arc<dyn Fn(DesktopCommand) -> bool + Send + Sync>;

impl DesktopShellBridge {
    /// Create a disabled/headless stub bridge (zero threads, zero OS resources).
    pub fn disabled() -> Self {
        let (_tx, rx) = mpsc::channel();
        Self {
            cmd_rx: rx,
            #[cfg(windows)]
            inner: None,
        }
    }

    /// Start the native Windows shell integration thread.
    pub fn start(
        egui_ctx: egui::Context,
        config: DesktopShellConfig,
        on_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
        interceptor: Option<CommandInterceptor>,
    ) -> Self {
        #[cfg(windows)]
        {
            let (tx, rx) = mpsc::channel();
            let wake: Arc<dyn Fn() + Send + Sync> = on_wakeup.unwrap_or_else(|| {
                let ctx_c = egui_ctx.clone();
                Arc::new(move || ctx_c.request_repaint())
            });
            let handle = win32::spawn_shell_thread(tx, wake, interceptor, config);
            Self {
                cmd_rx: rx,
                inner: handle,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (egui_ctx, config, on_wakeup, interceptor);
            Self::disabled()
        }
    }

    pub fn is_active(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Locate and cache the main visible `eframe` window `HWND` so Tray/SMTC can unhide it
    /// reliably even when `WM_PAINT` is paused while minimized to tray.
    pub fn capture_main_hwnd(&self) {
        #[cfg(windows)]
        if let Some(ref handle) = self.inner {
            handle.capture_main_hwnd();
        }
    }

    /// Immediately restore & bring the cached main window to the foreground (Win32).
    pub fn restore_main_window(&self) {
        #[cfg(windows)]
        if let Some(ref handle) = self.inner {
            handle.restore_main_window();
        }
    }

    /// Clone a lightweight status-sync handle usable from background `EventBus` listeners
    /// (for updating SMTC & tray tooltip while the main window is hidden to tray).
    #[cfg(windows)]
    pub fn status_updater(&self) -> Option<Arc<dyn Fn(DesktopShellStatus) + Send + Sync>> {
        self.inner.as_ref().map(|h| h.status_updater())
    }

    #[cfg(not(windows))]
    pub fn status_updater(&self) -> Option<Arc<dyn Fn(DesktopShellStatus) + Send + Sync>> {
        None
    }

    pub fn drain_commands(&self) -> Vec<DesktopCommand> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            out.push(cmd);
        }
        out
    }

    pub fn sync_status(&self, status: DesktopShellStatus) {
        #[cfg(windows)]
        if let Some(ref handle) = self.inner {
            handle.sync_status(status);
        }
        #[cfg(not(windows))]
        let _ = status;
    }

    pub fn update_config(&self, config: DesktopShellConfig) {
        #[cfg(windows)]
        if let Some(ref handle) = self.inner {
            handle.update_config(config);
        }
        #[cfg(not(windows))]
        let _ = config;
    }

    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        if let Some(handle) = self.inner.take() {
            handle.shutdown();
        }
    }
}

impl Drop for DesktopShellBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use souvlaki::{
        MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition,
        PlatformConfig,
    };
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_LEFT, VK_RIGHT,
        VK_SPACE,
    };
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, EnumWindows, GetCursorPos, GetMessageW, GetWindowLongPtrW,
        GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, LoadIconW,
        PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        SetWindowLongPtrW, ShowWindow, TrackPopupMenuEx, TranslateMessage, CREATESTRUCTW,
        GWLP_USERDATA, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, SW_RESTORE, SW_SHOW,
        TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_CREATE,
        WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    use super::{
        CommandInterceptor, DesktopCommand, DesktopShellConfig, DesktopShellStatus, Sender,
    };

    const WM_TRAY_ICON: u32 = WM_APP + 1;
    const WM_SYNC_STATE: u32 = WM_APP + 2;
    const TRAY_UID: u32 = 1;

    const HK_TOGGLE_PAUSE: i32 = 101;
    const HK_PREV: i32 = 102;
    const HK_NEXT: i32 = 103;
    const HK_DESKTOP_LYRICS: i32 = 104;
    const HK_FAVORITE: i32 = 105;

    const MENU_SHOW: usize = 1001;
    const MENU_TOGGLE_PAUSE: usize = 1002;
    const MENU_PREV: usize = 1003;
    const MENU_NEXT: usize = 1004;
    const MENU_DESKTOP_LYRICS: usize = 1005;
    const MENU_DESKTOP_LYRICS_LOCK: usize = 1006;
    const MENU_QUIT: usize = 1007;

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct SharedShellState {
        status: DesktopShellStatus,
        config: DesktopShellConfig,
    }

    pub struct Win32ShellHandle {
        hwnd: Arc<AtomicIsize>,
        main_hwnd: Arc<AtomicIsize>,
        shared: Arc<Mutex<SharedShellState>>,
        thread: Option<JoinHandle<()>>,
    }

    fn restore_hwnd_now(raw: isize) {
        if raw == 0 {
            return;
        }
        unsafe {
            let hwnd = raw as HWND;
            if IsWindow(hwnd) != 0 {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    struct EnumMainCtx {
        pid: u32,
        shell_hwnd: isize,
        found: isize,
    }

    unsafe extern "system" fn enum_find_main_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut EnumMainCtx);
        if hwnd as isize == ctx.shell_hwnd {
            return 1;
        }
        let mut win_pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut win_pid);
        if win_pid != ctx.pid || IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut buf = [0u16; 64];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let title = String::from_utf16_lossy(&buf[..len as usize]);
            if title == "Zusic" {
                ctx.found = hwnd as isize;
                return 0;
            }
        }
        1
    }

    impl Win32ShellHandle {
        pub fn capture_main_hwnd(&self) {
            let existing = self.main_hwnd.load(Ordering::Acquire);
            if existing != 0 && unsafe { IsWindow(existing as HWND) } != 0 {
                return;
            }
            let mut ctx = EnumMainCtx {
                pid: std::process::id(),
                shell_hwnd: self.hwnd.load(Ordering::Acquire),
                found: 0,
            };
            unsafe {
                EnumWindows(
                    Some(enum_find_main_window),
                    (&mut ctx as *mut EnumMainCtx) as LPARAM,
                );
            }
            if ctx.found != 0 {
                self.main_hwnd.store(ctx.found, Ordering::Release);
            }
        }

        pub fn restore_main_window(&self) {
            restore_hwnd_now(self.main_hwnd.load(Ordering::Acquire));
        }

        pub fn status_updater(&self) -> Arc<dyn Fn(DesktopShellStatus) + Send + Sync> {
            let hwnd = Arc::clone(&self.hwnd);
            let shared = Arc::clone(&self.shared);
            Arc::new(move |status: DesktopShellStatus| {
                {
                    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.status == status {
                        return;
                    }
                    guard.status = status;
                }
                let h = hwnd.load(Ordering::Acquire);
                if h != 0 {
                    unsafe {
                        PostMessageW(h as HWND, WM_SYNC_STATE, 0, 0);
                    }
                }
            })
        }

        pub fn sync_status(&self, status: DesktopShellStatus) {
            {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.status == status {
                    return;
                }
                guard.status = status;
            }
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_SYNC_STATE, 0, 0);
                }
            }
        }

        pub fn update_config(&self, config: DesktopShellConfig) {
            {
                let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                if guard.config == config {
                    return;
                }
                guard.config = config;
            }
            let h = self.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_SYNC_STATE, 1, 0);
                }
            }
        }

        pub fn shutdown(mut self) {
            let h = self.hwnd.swap(0, Ordering::AcqRel);
            if h != 0 {
                unsafe {
                    PostMessageW(h as HWND, WM_CLOSE, 0, 0);
                }
            }
            if let Some(jh) = self.thread.take() {
                let _ = jh.join();
            }
        }
    }

    struct ThreadWindowState {
        cmd_tx: Sender<DesktopCommand>,
        wake: Arc<dyn Fn() + Send + Sync>,
        interceptor: Option<CommandInterceptor>,
        main_hwnd: Arc<AtomicIsize>,
        shared: Arc<Mutex<SharedShellState>>,
        tray_added: bool,
        hotkeys_registered: bool,
        smtc_enabled: bool,
        smtc: Option<MediaControls>,
        last_smtc_meta_key: String,
        last_tooltip: String,
        taskbar_created_msg: u32,
    }

    impl ThreadWindowState {
        fn send_cmd(&self, cmd: DesktopCommand) {
            if matches!(
                cmd,
                DesktopCommand::ShowMainWindow | DesktopCommand::QuitApp
            ) {
                restore_hwnd_now(self.main_hwnd.load(Ordering::Acquire));
            }
            if let Some(ref intercept) = self.interceptor {
                if intercept(cmd) {
                    return;
                }
            }
            let _ = self.cmd_tx.send(cmd);
            (self.wake)();
        }

        unsafe fn add_or_update_tray(&mut self, hwnd: HWND, tip: &str, force_add: bool) {
            let hinstance = GetModuleHandleW(null());
            let icon = {
                let embedded = LoadIconW(hinstance, std::ptr::without_provenance::<u16>(1));
                if !embedded.is_null() {
                    embedded
                } else {
                    LoadIconW(null_mut(), IDI_APPLICATION)
                }
            };

            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_UID;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = WM_TRAY_ICON;
            nid.hIcon = icon;

            let wide_tip: Vec<u16> = tip.encode_utf16().take(127).collect();
            for (i, &ch) in wide_tip.iter().enumerate() {
                nid.szTip[i] = ch;
            }
            nid.szTip[wide_tip.len().min(127)] = 0;

            if !self.tray_added || force_add {
                if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                    self.tray_added = true;
                    self.last_tooltip = tip.to_string();
                }
            } else if self.last_tooltip != tip {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                self.last_tooltip = tip.to_string();
            }
        }

        unsafe fn remove_tray(&mut self, hwnd: HWND) {
            if !self.tray_added {
                return;
            }
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_UID;
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            self.tray_added = false;
        }

        unsafe fn set_hotkeys(&mut self, hwnd: HWND, enable: bool) {
            if enable == self.hotkeys_registered {
                return;
            }
            if enable {
                let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
                let bindings = [
                    (HK_TOGGLE_PAUSE, VK_SPACE as u32, "Ctrl+Alt+Space"),
                    (HK_PREV, VK_LEFT as u32, "Ctrl+Alt+Left"),
                    (HK_NEXT, VK_RIGHT as u32, "Ctrl+Alt+Right"),
                    (HK_DESKTOP_LYRICS, b'L' as u32, "Ctrl+Alt+L"),
                    (HK_FAVORITE, b'S' as u32, "Ctrl+Alt+S"),
                ];
                for (id, vk, label) in bindings {
                    if RegisterHotKey(hwnd, id, mods, vk) == 0 {
                        tracing::debug!(
                            "Global hotkey {} could not be registered (possibly used by another app)",
                            label
                        );
                    }
                }
                self.hotkeys_registered = true;
            } else {
                for id in [
                    HK_TOGGLE_PAUSE,
                    HK_PREV,
                    HK_NEXT,
                    HK_DESKTOP_LYRICS,
                    HK_FAVORITE,
                ] {
                    let _ = UnregisterHotKey(hwnd, id);
                }
                self.hotkeys_registered = false;
            }
        }

        fn ensure_smtc(&mut self, hwnd: HWND, enable: bool) {
            if enable == self.smtc_enabled {
                return;
            }
            if !enable {
                self.smtc = None;
                self.smtc_enabled = false;
                self.last_smtc_meta_key.clear();
                return;
            }
            let platform_cfg = PlatformConfig {
                dbus_name: "zusic",
                display_name: "Zusic",
                hwnd: Some(hwnd),
            };
            match MediaControls::new(platform_cfg) {
                Ok(mut controls) => {
                    let tx = self.cmd_tx.clone();
                    let wake = Arc::clone(&self.wake);
                    let interceptor = self.interceptor.clone();
                    let main_hwnd = Arc::clone(&self.main_hwnd);
                    if let Err(err) = controls.attach(move |ev: MediaControlEvent| {
                        let mapped = match ev {
                            MediaControlEvent::Play => Some(DesktopCommand::Play),
                            MediaControlEvent::Pause => Some(DesktopCommand::Pause),
                            MediaControlEvent::Toggle => Some(DesktopCommand::TogglePlayPause),
                            MediaControlEvent::Next => Some(DesktopCommand::Next),
                            MediaControlEvent::Previous => Some(DesktopCommand::Prev),
                            MediaControlEvent::Stop => Some(DesktopCommand::Stop),
                            MediaControlEvent::SetPosition(MediaPosition(dur)) => {
                                Some(DesktopCommand::SeekToMs(dur.as_millis() as u64))
                            }
                            MediaControlEvent::Raise => Some(DesktopCommand::ShowMainWindow),
                            MediaControlEvent::Quit => Some(DesktopCommand::QuitApp),
                            _ => None,
                        };
                        if let Some(cmd) = mapped {
                            if matches!(
                                cmd,
                                DesktopCommand::ShowMainWindow | DesktopCommand::QuitApp
                            ) {
                                restore_hwnd_now(main_hwnd.load(Ordering::Acquire));
                            }
                            if let Some(ref ic) = interceptor {
                                if ic(cmd) {
                                    return;
                                }
                            }
                            let _ = tx.send(cmd);
                            (wake)();
                        }
                    }) {
                        tracing::warn!("Failed to attach Windows SMTC media controls: {:?}", err);
                    } else {
                        self.smtc = Some(controls);
                        self.smtc_enabled = true;
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "Failed to initialize Windows SMTC media controls: {:?}",
                        err
                    );
                }
            }
        }

        unsafe fn apply_sync(&mut self, hwnd: HWND) {
            let (status, cfg) = {
                let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                (guard.status.clone(), guard.config)
            };

            self.set_hotkeys(hwnd, cfg.enable_hotkeys);
            self.ensure_smtc(hwnd, cfg.enable_smtc);

            if cfg.enable_tray {
                let tip = if status.title.is_empty() {
                    "Zusic 音乐".to_string()
                } else if status.artist.is_empty() {
                    format!("Zusic · {}", status.title)
                } else {
                    format!("Zusic · {} - {}", status.title, status.artist)
                };
                self.add_or_update_tray(hwnd, &tip, false);
            } else {
                self.remove_tray(hwnd);
            }

            if let Some(ref mut smtc) = self.smtc {
                let meta_key = format!(
                    "{}|{}|{}|{:?}|{:?}",
                    status.title, status.artist, status.album, status.cover_url, status.duration_ms
                );
                if meta_key != self.last_smtc_meta_key {
                    let meta = MediaMetadata {
                        title: (!status.title.is_empty()).then_some(status.title.as_str()),
                        artist: (!status.artist.is_empty()).then_some(status.artist.as_str()),
                        album: (!status.album.is_empty()).then_some(status.album.as_str()),
                        cover_url: status.cover_url.as_deref(),
                        duration: status.duration_ms.map(Duration::from_millis),
                    };
                    let _ = smtc.set_metadata(meta);
                    self.last_smtc_meta_key = meta_key;
                }
                let playback = if status.is_playing {
                    MediaPlayback::Playing {
                        progress: Some(MediaPosition(Duration::from_millis(status.position_ms))),
                    }
                } else if status.is_paused {
                    MediaPlayback::Paused {
                        progress: Some(MediaPosition(Duration::from_millis(status.position_ms))),
                    }
                } else {
                    MediaPlayback::Stopped
                };
                let _ = smtc.set_playback(playback);
            }
        }

        unsafe fn show_tray_context_menu(&self, hwnd: HWND) {
            let status = {
                let guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                guard.status.clone()
            };
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let play_label = if status.is_playing {
                "暂停播放"
            } else {
                "继续播放"
            };
            let lrc_label = if status.desktop_lyrics_open {
                "隐藏桌面歌词"
            } else {
                "显示桌面歌词"
            };
            let lock_label = if status.desktop_lyrics_locked {
                "解锁桌面歌词"
            } else {
                "锁定桌面歌词"
            };

            let items: &[(usize, Option<&str>)] = &[
                (MENU_SHOW, Some("显示 Zusic 主窗口")),
                (0, None),
                (MENU_TOGGLE_PAUSE, Some(play_label)),
                (MENU_PREV, Some("上一首")),
                (MENU_NEXT, Some("下一首")),
                (0, None),
                (MENU_DESKTOP_LYRICS, Some(lrc_label)),
                (MENU_DESKTOP_LYRICS_LOCK, Some(lock_label)),
                (0, None),
                (MENU_QUIT, Some("退出 Zusic")),
            ];
            for &(id, label_opt) in items {
                match label_opt {
                    Some(text) => {
                        let w = wide_null(text);
                        AppendMenuW(menu, MF_STRING, id, w.as_ptr());
                    }
                    None => {
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                    }
                }
            }

            let mut pt: POINT = std::mem::zeroed();
            GetCursorPos(&mut pt);
            SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenuEx(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                pt.x,
                pt.y,
                hwnd,
                null(),
            ) as usize;
            DestroyMenu(menu);
            PostMessageW(hwnd, WM_NULL, 0, 0);

            let cmd = match chosen {
                MENU_SHOW => Some(DesktopCommand::ShowMainWindow),
                MENU_TOGGLE_PAUSE => Some(DesktopCommand::TogglePlayPause),
                MENU_PREV => Some(DesktopCommand::Prev),
                MENU_NEXT => Some(DesktopCommand::Next),
                MENU_DESKTOP_LYRICS => Some(DesktopCommand::ToggleDesktopLyrics),
                MENU_DESKTOP_LYRICS_LOCK => Some(DesktopCommand::ToggleDesktopLyricsLock),
                MENU_QUIT => Some(DesktopCommand::QuitApp),
                _ => None,
            };
            if let Some(c) = cmd {
                self.send_cmd(c);
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_CREATE {
            let cs = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return 0;
        }
        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ThreadWindowState;
        if state_ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state = &mut *state_ptr;

        if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
            let enable_tray = state
                .shared
                .lock()
                .map(|g| g.config.enable_tray)
                .unwrap_or(true);
            if enable_tray {
                let tip = if state.last_tooltip.is_empty() {
                    "Zusic 音乐".to_string()
                } else {
                    state.last_tooltip.clone()
                };
                state.add_or_update_tray(hwnd, &tip, true);
            }
            return 0;
        }

        match msg {
            WM_SYNC_STATE => {
                state.apply_sync(hwnd);
                0
            }
            WM_TRAY_ICON => {
                let event = (lparam & 0xFFFF) as u32;
                if event == WM_LBUTTONUP || event == WM_LBUTTONDBLCLK {
                    state.send_cmd(DesktopCommand::ShowMainWindow);
                } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                    state.show_tray_context_menu(hwnd);
                }
                0
            }
            WM_HOTKEY => {
                let cmd = match wparam as i32 {
                    HK_TOGGLE_PAUSE => Some(DesktopCommand::TogglePlayPause),
                    HK_PREV => Some(DesktopCommand::Prev),
                    HK_NEXT => Some(DesktopCommand::Next),
                    HK_DESKTOP_LYRICS => Some(DesktopCommand::ToggleDesktopLyrics),
                    HK_FAVORITE => Some(DesktopCommand::ToggleFavorite),
                    _ => None,
                };
                if let Some(c) = cmd {
                    state.send_cmd(c);
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                state.remove_tray(hwnd);
                state.set_hotkeys(hwnd, false);
                state.smtc = None;
                state.smtc_enabled = false;
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    pub fn spawn_shell_thread(
        cmd_tx: Sender<DesktopCommand>,
        wake: Arc<dyn Fn() + Send + Sync>,
        interceptor: Option<CommandInterceptor>,
        config: DesktopShellConfig,
    ) -> Option<Win32ShellHandle> {
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let main_hwnd_slot = Arc::new(AtomicIsize::new(0));
        let shared = Arc::new(Mutex::new(SharedShellState {
            status: DesktopShellStatus::default(),
            config,
        }));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();

        let hwnd_c = Arc::clone(&hwnd_slot);
        let main_hwnd_c = Arc::clone(&main_hwnd_slot);
        let shared_c = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("zusic-win32-shell".to_string())
            .spawn(move || unsafe {
                let hinstance = GetModuleHandleW(null());
                let class_name = wide_null("ZusicDesktopShellWindowClass");
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                    lpszClassName: class_name.as_ptr(),
                };
                let _ = RegisterClassW(&wc);

                let taskbar_msg_name = wide_null("TaskbarCreated");
                let taskbar_created_msg = RegisterWindowMessageW(taskbar_msg_name.as_ptr());

                let mut boxed_state = Box::new(ThreadWindowState {
                    cmd_tx,
                    wake,
                    interceptor,
                    main_hwnd: main_hwnd_c,
                    shared: shared_c,
                    tray_added: false,
                    hotkeys_registered: false,
                    smtc_enabled: false,
                    smtc: None,
                    last_smtc_meta_key: String::new(),
                    last_tooltip: String::new(),
                    taskbar_created_msg,
                });
                let state_raw = boxed_state.as_mut() as *mut ThreadWindowState;

                let title = wide_null("ZusicShellHelper");
                let hwnd = CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    state_raw as *const c_void,
                );
                if hwnd.is_null() {
                    let _ = ready_tx.send(false);
                    return;
                }

                hwnd_c.store(hwnd as isize, Ordering::Release);
                boxed_state.apply_sync(hwnd);
                let _ = ready_tx.send(true);

                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                // Clear pointer before dropping boxed_state so any late messages cannot deref it.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                hwnd_c.store(0, Ordering::Release);
                drop(boxed_state);
            })
            .ok()?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Win32ShellHandle {
                hwnd: hwnd_slot,
                main_hwnd: main_hwnd_slot,
                shared,
                thread: Some(thread),
            }),
            _ => {
                let h = hwnd_slot.swap(0, Ordering::AcqRel);
                if h != 0 {
                    unsafe {
                        PostMessageW(h as HWND, WM_CLOSE, 0, 0);
                    }
                }
                let _ = thread.join();
                None
            }
        }
    }
}
