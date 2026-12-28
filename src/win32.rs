//! Native Win32 integration:
//! - Single-instance mutex & wake-up
//! - Dedicated message-only window thread for AddClipboardFormatListener, RegisterHotKey & Shell_NotifyIconW
//! - Real CF_UNICODETEXT, CF_HDROP, and CF_DIB (PNG) capture & restore
//! - Reliable SendInput Ctrl+V paste with previous-window focus restoration
//! - Friendly source app resolution & DWM rounded-corner dark/light styling

use crate::config;
use std::ffi::OsStr;
use std::fs::File;
use std::io::BufWriter;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{
    GetLastError, CloseHandle, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, BITMAPINFOHEADER, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, RegisterHotKey, SendInput, UnregisterHotKey, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
};
use windows_sys::Win32::UI::Shell::{
    DragQueryFileW, ShellExecuteW, Shell_NotifyIconW, DROPFILES, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, LoadIconW, LoadImageW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetWindowPos,
    TrackPopupMenu, TranslateMessage, CREATESTRUCTW, HWND_MESSAGE, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTSIZE, LR_SHARED, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, SWP_NOACTIVATE,
    SWP_NOZORDER, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    WM_APP, WM_CLIPBOARDUPDATE, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_RBUTTONUP, WNDCLASSEXW,
};

const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const BI_RGB: u32 = 0;

const HOST_CLASS: &str = "CopyVaultWin32Host";
const TRAY_ID: u32 = 1001;
const HOTKEY_ID: i32 = 1;

const WM_TRAY: u32 = WM_APP + 1;
pub const WM_APP_SHOW: u32 = WM_APP + 2;
pub const WM_APP_RELOAD_HOTKEY: u32 = WM_APP + 3;
pub const WM_APP_UPDATE_TRAY: u32 = WM_APP + 4;
pub const WM_APP_QUIT: u32 = WM_APP + 5;

const MENU_OPEN: usize = 1;
const MENU_STACK_NEXT: usize = 2;
const MENU_PAUSE: usize = 3;
const MENU_SETTINGS: usize = 4;
const MENU_CLEAR: usize = 5;
const MENU_EXIT: usize = 6;

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone)]
pub enum HostEvent {
    ClipboardChanged(CapturedClip),
    ShowHistory,
    OpenSettings,
    PasteStackNext,
    TogglePause,
    ClearUnpinned,
    Exit,
}

#[derive(Debug, Clone)]
pub struct CapturedClip {
    pub kind: String,
    pub content: String,
    pub preview: String,
    pub image_path: String,
    pub image_w: i64,
    pub image_h: i64,
    pub size_bytes: i64,
    pub source_app: String,
    pub window_title: String,
    pub source_pid: u32,
}

#[derive(Debug, Clone, Default)]
pub struct HotkeyStatus {
    pub requested: String,
    pub active: String,
    pub conflict: bool,
    pub error: String,
}

struct HostState {
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
    hotkey_cfg: Mutex<String>,
    hotkey_status: Arc<Mutex<HotkeyStatus>>,
    hotkey_ack: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    paused: Mutex<bool>,
}

static HOST_STATE: Mutex<Option<Arc<HostState>>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Ensures only one CopyVault instance runs. Returns Some(mutex_handle) if we are the primary instance.
pub fn acquire_single_instance() -> Option<isize> {
    let name = wide("Local\\CopyVaultV3_SingleInstance");
    let handle = unsafe { CreateMutexW(ptr::null(), 1, name.as_ptr()) };
    if handle.is_null() {
        return Some(0);
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe { CloseHandle(handle) };
        let cls = wide(HOST_CLASS);
        let hwnd = unsafe { FindWindowW(cls.as_ptr(), ptr::null()) };
        if !hwnd.is_null() {
            unsafe { PostMessageW(hwnd, WM_APP_SHOW, 0, 0) };
        }
        return None;
    }
    Some(handle as isize)
}

pub fn capture_foreground_target() {
    let hwnd = unsafe { GetForegroundWindow() };
    if !hwnd.is_null() {
        LAST_TARGET_HWND.store(hwnd as isize, Ordering::SeqCst);
    }
}

pub fn last_foreground_target() -> isize {
    LAST_TARGET_HWND.load(Ordering::SeqCst)
}

pub fn restore_focus_and_paste(target_hwnd: isize) {
    if target_hwnd != 0 {
        unsafe { SetForegroundWindow(target_hwnd as HWND) };
    }
    std::thread::sleep(Duration::from_millis(90));
    send_ctrl_v();
}

pub fn set_window_foreground(hwnd: isize) {
    if hwnd != 0 {
        unsafe { SetForegroundWindow(hwnd as HWND) };
    }
}

pub fn apply_dwm_styling(hwnd: isize, dark: bool) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    // DWMWA_USE_IMMERSIVE_DARK_MODE = 20
    let dark_val: i32 = if dark { 1 } else { 0 };
    unsafe {
        DwmSetWindowAttribute(h, 20, &dark_val as *const _ as _, 4);
    }
    // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2
    let round_val: i32 = 2;
    unsafe {
        DwmSetWindowAttribute(h, 33, &round_val as *const _ as _, 4);
    }
    // DWMWA_BORDER_COLOR = 34
    let border: u32 = if dark { 0x003f3632 } else { 0x00d8d5d0 };
    unsafe {
        DwmSetWindowAttribute(h, 34, &border as *const _ as _, 4);
    }
}

pub fn position_popup(hwnd: isize, width: i32, height: i32, mode: &str) {
    if hwnd == 0 {
        return;
    }
    let mut pt = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pt) };
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
        rcWork: RECT { left: 0, top: 0, right: 1920, bottom: 1040 },
        dwFlags: 0,
    };
    unsafe { GetMonitorInfoW(hmon, &mut mi) };
    let work = mi.rcWork;

    let (mut x, mut y) = if mode == "cursor" {
        (pt.x - width / 4, pt.y + 18)
    } else {
        (
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 3,
        )
    };

    if x + width > work.right - 12 {
        x = work.right - width - 12;
    }
    if x < work.left + 12 {
        x = work.left + 12;
    }
    if y + height > work.bottom - 12 {
        y = work.bottom - height - 12;
    }
    if y < work.top + 12 {
        y = work.top + 12;
    }

    unsafe {
        SetWindowPos(hwnd as HWND, ptr::null_mut(), x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

pub fn start_host_thread(
    initial_hotkey: String,
    initial_paused: bool,
    hotkey_status: Arc<Mutex<HotkeyStatus>>,
    on_event: Arc<dyn Fn(HostEvent) + Send + Sync>,
) {
    let state = Arc::new(HostState {
        on_event,
        hotkey_cfg: Mutex::new(initial_hotkey),
        hotkey_status,
        hotkey_ack: Mutex::new(None),
        paused: Mutex::new(initial_paused),
    });
    *HOST_STATE.lock().unwrap() = Some(state);

    std::thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        let cls = wide(HOST_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(host_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: cls.as_ptr(),
            hIconSm: ptr::null_mut(),
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            cls.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        );
        if hwnd.is_null() {
            config::log("[host] Failed to create message-only window");
            return;
        }
        HOST_HWND.store(hwnd as isize, Ordering::SeqCst);

        AddClipboardFormatListener(hwnd);
        add_tray_icon(hwnd);
        register_configured_hotkey(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        UnregisterHotKey(hwnd, HOTKEY_ID);
        RemoveClipboardFormatListener(hwnd);
        remove_tray_icon(hwnd);
        DestroyWindow(hwnd);
        HOST_HWND.store(0, Ordering::SeqCst);
    });
}

pub fn reload_hotkey(hotkey: &str) {
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(state) = HOST_STATE.lock().unwrap().as_ref() {
        *state.hotkey_cfg.lock().unwrap() = hotkey.to_string();
        *state.hotkey_ack.lock().unwrap() = Some(tx);
    }
    let hwnd = HOST_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_APP_RELOAD_HOTKEY, 0, 0) };
        let _ = rx.recv_timeout(Duration::from_millis(500));
    }
}

pub fn update_tray_paused(paused: bool) {
    if let Some(state) = HOST_STATE.lock().unwrap().as_ref() {
        *state.paused.lock().unwrap() = paused;
    }
    let hwnd = HOST_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_APP_UPDATE_TRAY, 0, 0) };
    }
}

pub fn shutdown_host() {
    let hwnd = HOST_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe { PostMessageW(hwnd as HWND, WM_APP_QUIT, 0, 0) };
    }
}

fn emit(ev: HostEvent) {
    let cb = HOST_STATE.lock().unwrap().as_ref().map(|s| s.on_event.clone());
    if let Some(cb) = cb {
        cb(ev);
    }
}

unsafe fn load_app_icon() -> *mut core::ffi::c_void {
    let hinst = GetModuleHandleW(ptr::null());
    // Embedded icon resource ID 1 from winresource
    let icon = LoadImageW(hinst, 1usize as *const u16, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED);
    if !icon.is_null() {
        return icon;
    }
    LoadIconW(ptr::null_mut(), IDI_APPLICATION) as _
}

unsafe fn fill_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    let w = wide(text);
    let max = nid.szTip.len().saturating_sub(1);
    for (i, ch) in w.iter().take(max).enumerate() {
        nid.szTip[i] = *ch;
    }
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = load_app_icon() as _;
    fill_tip(&mut nid, "CopyVault — Clipboard Manager");
    Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn update_tray_tip(hwnd: HWND, paused: bool) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_TIP;
    let tip = if paused {
        "CopyVault (Paused)"
    } else {
        "CopyVault — Clipboard Manager"
    };
    fill_tip(&mut nid, tip);
    Shell_NotifyIconW(NIM_MODIFY, &nid);
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    Shell_NotifyIconW(NIM_DELETE, &nid);
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let paused = HOST_STATE
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| *s.paused.lock().unwrap())
        .unwrap_or(false);

    let open = wide("Open CopyVault");
    let stack = wide("Paste Next from Stack");
    let pause = wide("Pause Capture");
    let settings = wide("Settings");
    let clear = wide("Clear Unpinned History");
    let exit = wide("Exit");

    AppendMenuW(menu, MF_STRING, MENU_OPEN, open.as_ptr());
    AppendMenuW(menu, MF_STRING, MENU_STACK_NEXT, stack.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    AppendMenuW(
        menu,
        MF_STRING | if paused { MF_CHECKED } else { 0 },
        MENU_PAUSE,
        pause.as_ptr(),
    );
    AppendMenuW(menu, MF_STRING, MENU_SETTINGS, settings.as_ptr());
    AppendMenuW(menu, MF_STRING, MENU_CLEAR, clear.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
    AppendMenuW(menu, MF_STRING, MENU_EXIT, exit.as_ptr());

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        ptr::null(),
    );
    DestroyMenu(menu);

    match cmd as usize {
        MENU_OPEN => emit(HostEvent::ShowHistory),
        MENU_STACK_NEXT => emit(HostEvent::PasteStackNext),
        MENU_PAUSE => emit(HostEvent::TogglePause),
        MENU_SETTINGS => emit(HostEvent::OpenSettings),
        MENU_CLEAR => emit(HostEvent::ClearUnpinned),
        MENU_EXIT => emit(HostEvent::Exit),
        _ => {}
    }
}

unsafe fn register_configured_hotkey(hwnd: HWND) {
    UnregisterHotKey(hwnd, HOTKEY_ID);
    let (requested, status_arc) = {
        let guard = HOST_STATE.lock().unwrap();
        let Some(state) = guard.as_ref() else { return };
        let pair = (state.hotkey_cfg.lock().unwrap().clone(), state.hotkey_status.clone());
        pair
    };

    let req_norm = requested.trim().to_ascii_lowercase();
    if let Some((mods, vk)) = parse_hotkey(&req_norm) {
        if RegisterHotKey(hwnd, HOTKEY_ID, mods | MOD_NOREPEAT, vk) != 0 {
            *status_arc.lock().unwrap() = HotkeyStatus {
                requested: req_norm.clone(),
                active: req_norm,
                conflict: false,
                error: String::new(),
            };
            return;
        }
        let err = GetLastError();
        config::log(&format!("[hotkey] RegisterHotKey failed for '{req_norm}' (err={err})"));

        // Smart fallback so the user always has a working hotkey out of the box
        for fb in ["ctrl+shift+v", "alt+v", "win+shift+v"] {
            if fb == req_norm {
                continue;
            }
            if let Some((fm, fv)) = parse_hotkey(fb) {
                if RegisterHotKey(hwnd, HOTKEY_ID, fm | MOD_NOREPEAT, fv) != 0 {
                    *status_arc.lock().unwrap() = HotkeyStatus {
                        requested: req_norm.clone(),
                        active: fb.to_string(),
                        conflict: true,
                        error: format!(
                            "'{req_norm}' is reserved by Windows or another app (err {err}). Using '{fb}' instead."
                        ),
                    };
                    return;
                }
            }
        }
        *status_arc.lock().unwrap() = HotkeyStatus {
            requested: req_norm,
            active: String::new(),
            conflict: true,
            error: format!("Could not register hotkey (err {err})."),
        };
    } else {
        *status_arc.lock().unwrap() = HotkeyStatus {
            requested: req_norm.clone(),
            active: String::new(),
            conflict: true,
            error: format!("Invalid hotkey syntax: '{req_norm}'."),
        };
    }
}

pub fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut vk: Option<u32> = None;
    for part in s.replace(' ', "").to_ascii_lowercase().split('+') {
        match part {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "meta" | "super" => mods |= MOD_WIN,
            "space" => vk = Some(0x20),
            "enter" | "return" => vk = Some(0x0D),
            "tab" => vk = Some(0x09),
            "esc" | "escape" => vk = Some(0x1B),
            "`" | "backquote" => vk = Some(0xC0),
            p if p.len() == 2 && p.starts_with('f') => {
                if let Ok(n) = p[1..].parse::<u32>() {
                    if (1..=12).contains(&n) {
                        vk = Some(0x6F + n);
                    }
                }
            }
            p if p.len() == 1 => {
                let ch = p.as_bytes()[0];
                if ch.is_ascii_alphanumeric() {
                    vk = Some(ch.to_ascii_uppercase() as u32);
                }
            }
            _ => {}
        }
    }
    vk.map(|k| (mods, k))
}

unsafe extern "system" fn host_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if let Some(clip) = read_clipboard() {
                emit(HostEvent::ClipboardChanged(clip));
            }
            0
        }
        WM_HOTKEY => {
            if wparam as i32 == HOTKEY_ID {
                emit(HostEvent::ShowHistory);
            }
            0
        }
        WM_TRAY => {
            let ev = (lparam as u32) & 0xFFFF;
            match ev {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => emit(HostEvent::ShowHistory),
                WM_RBUTTONUP => show_tray_menu(hwnd),
                _ => {}
            }
            0
        }
        WM_APP_SHOW => {
            emit(HostEvent::ShowHistory);
            0
        }
        WM_APP_RELOAD_HOTKEY => {
            register_configured_hotkey(hwnd);
            if let Some(state) = HOST_STATE.lock().unwrap().as_ref() {
                if let Some(tx) = state.hotkey_ack.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            }
            0
        }
        WM_APP_UPDATE_TRAY => {
            let paused = HOST_STATE
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| *s.paused.lock().unwrap())
                .unwrap_or(false);
            update_tray_tip(hwnd, paused);
            0
        }
        WM_APP_QUIT => {
            PostQuitMessage(0);
            0
        }
        WM_COMMAND | WM_DESTROY => {
            let _ = lparam as *const CREATESTRUCTW;
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn read_clipboard() -> Option<CapturedClip> {
    let mut opened = false;
    for _ in 0..4 {
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !opened {
        return None;
    }

    let (source_app, window_title, source_pid) = foreground_app_info();

    let result = unsafe {
        if IsClipboardFormatAvailable(CF_HDROP) != 0 {
            read_hdrop(&source_app, &window_title, source_pid)
        } else if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
            read_unicode_text(&source_app, &window_title, source_pid)
        } else if IsClipboardFormatAvailable(CF_DIB) != 0 {
            read_dib_to_png(&source_app, &window_title, source_pid)
        } else {
            None
        }
    };

    unsafe { CloseClipboard() };
    result
}

unsafe fn read_hdrop(source_app: &str, window_title: &str, source_pid: u32) -> Option<CapturedClip> {
    let h = GetClipboardData(CF_HDROP);
    if h.is_null() {
        return None;
    }
    let count = DragQueryFileW(h as _, 0xFFFFFFFF, ptr::null_mut(), 0);
    if count == 0 {
        return None;
    }
    let mut files = Vec::with_capacity(count as usize);
    for i in 0..count {
        let len = DragQueryFileW(h as _, i, ptr::null_mut(), 0);
        if len == 0 {
            continue;
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        DragQueryFileW(h as _, i, buf.as_mut_ptr(), len + 1);
        files.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    if files.is_empty() {
        return None;
    }
    let content = files.join("\n");
    let names: Vec<String> = files
        .iter()
        .take(3)
        .filter_map(|p| Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
    let preview = if files.len() > 3 {
        format!("{} files: {}, …", files.len(), names.join(", "))
    } else {
        format!("{} file(s): {}", files.len(), names.join(", "))
    };
    Some(CapturedClip {
        kind: "files".to_string(),
        size_bytes: content.len() as i64,
        content,
        preview,
        image_path: String::new(),
        image_w: 0,
        image_h: 0,
        source_app: source_app.to_string(),
        window_title: window_title.to_string(),
        source_pid,
    })
}

unsafe fn read_unicode_text(source_app: &str, window_title: &str, source_pid: u32) -> Option<CapturedClip> {
    let h = GetClipboardData(CF_UNICODETEXT);
    if h.is_null() {
        return None;
    }
    let ptr = GlobalLock(h as _) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let max_u16 = (GlobalSize(h as _) / 2).min(4_000_000);
    let slice = std::slice::from_raw_parts(ptr, max_u16);
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let text = String::from_utf16_lossy(&slice[..end]);
    GlobalUnlock(h as _);

    if text.trim().is_empty() {
        return None;
    }
    let preview = crate::db::make_preview(&text);
    Some(CapturedClip {
        kind: "text".to_string(),
        size_bytes: text.len() as i64,
        content: text,
        preview,
        image_path: String::new(),
        image_w: 0,
        image_h: 0,
        source_app: source_app.to_string(),
        window_title: window_title.to_string(),
        source_pid,
    })
}

unsafe fn read_dib_to_png(source_app: &str, window_title: &str, source_pid: u32) -> Option<CapturedClip> {
    let h = GetClipboardData(CF_DIB);
    if h.is_null() {
        return None;
    }
    let size = GlobalSize(h as _);
    if size < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let base = GlobalLock(h as _) as *const u8;
    if base.is_null() {
        return None;
    }
    let raw = std::slice::from_raw_parts(base, size).to_vec();
    GlobalUnlock(h as _);

    let bih = ptr::read_unaligned(raw.as_ptr() as *const BITMAPINFOHEADER);
    let width = bih.biWidth;
    let height_raw = bih.biHeight;
    let top_down = height_raw < 0;
    let height = height_raw.unsigned_abs();
    let bpp = bih.biBitCount;
    let compression = bih.biCompression;

    if width <= 0 || height == 0 || width > 8000 || height > 8000 {
        return None;
    }
    if compression != BI_RGB && compression != 3 /* BI_BITFIELDS */ {
        return None;
    }
    if bpp != 24 && bpp != 32 {
        return None;
    }

    let w = width as u32;
    let h_px = height;
    let mut header_offset = bih.biSize as usize;
    let mut r_mask: u32 = 0x00FF_0000;
    let mut g_mask: u32 = 0x0000_FF00;
    let mut b_mask: u32 = 0x0000_00FF;
    if compression == 3 && raw.len() >= header_offset + 12 {
        if bih.biSize == 40 {
            r_mask = u32::from_le_bytes(raw[40..44].try_into().unwrap());
            g_mask = u32::from_le_bytes(raw[44..48].try_into().unwrap());
            b_mask = u32::from_le_bytes(raw[48..52].try_into().unwrap());
            header_offset += 12;
        } else if bih.biSize >= 52 {
            // BITMAPV4HEADER / BITMAPV5HEADER embed masks inside header starting at offset 40
            r_mask = u32::from_le_bytes(raw[40..44].try_into().unwrap());
            g_mask = u32::from_le_bytes(raw[44..48].try_into().unwrap());
            b_mask = u32::from_le_bytes(raw[48..52].try_into().unwrap());
        }
    }
    if bih.biClrUsed > 0 {
        header_offset += (bih.biClrUsed as usize) * 4;
    }
    if header_offset >= raw.len() {
        return None;
    }

    let stride = (((w as usize) * (bpp as usize) + 31) / 32) * 4;
    if header_offset + stride * (h_px as usize) > raw.len() {
        return None;
    }

    let extract_channel = |px: u32, mask: u32| -> u8 {
        if mask == 0 {
            return 0;
        }
        let shift = mask.trailing_zeros();
        let max = (mask >> shift) as u32;
        if max == 0 {
            0
        } else {
            (((px & mask) >> shift) * 255 / max) as u8
        }
    };

    let pixels = &raw[header_offset..];
    let mut rgba = vec![0u8; (w as usize) * (h_px as usize) * 4];
    for y in 0..h_px as usize {
        let src_y = if top_down { y } else { h_px as usize - 1 - y };
        let src_row = &pixels[src_y * stride..src_y * stride + stride];
        let dst_row = &mut rgba[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
        if bpp == 32 {
            for x in 0..w as usize {
                if compression == 3 {
                    let px = u32::from_le_bytes(src_row[x * 4..x * 4 + 4].try_into().unwrap());
                    dst_row[x * 4] = extract_channel(px, r_mask);
                    dst_row[x * 4 + 1] = extract_channel(px, g_mask);
                    dst_row[x * 4 + 2] = extract_channel(px, b_mask);
                } else {
                    dst_row[x * 4] = src_row[x * 4 + 2];
                    dst_row[x * 4 + 1] = src_row[x * 4 + 1];
                    dst_row[x * 4 + 2] = src_row[x * 4];
                }
                dst_row[x * 4 + 3] = 255;
            }
        } else {
            for x in 0..w as usize {
                dst_row[x * 4] = src_row[x * 3 + 2];
                dst_row[x * 4 + 1] = src_row[x * 3 + 1];
                dst_row[x * 4 + 2] = src_row[x * 3];
                dst_row[x * 4 + 3] = 255;
            }
        }
    }

    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = config::thumb_dir().join(format!("{ms}.png"));
    let file = File::create(&path).ok()?;
    let writer = BufWriter::new(file);
    let mut enc = png::Encoder::new(writer, w, h_px);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut wtr = enc.write_header().ok()?;
    wtr.write_image_data(&rgba).ok()?;
    drop(wtr);

    let file_size = std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0);
    Some(CapturedClip {
        kind: "image".to_string(),
        content: String::new(),
        preview: format!("Image {w}×{h_px}"),
        image_path: path.to_string_lossy().to_string(),
        image_w: w as i64,
        image_h: h_px as i64,
        size_bytes: file_size,
        source_app: source_app.to_string(),
        window_title: window_title.to_string(),
        source_pid,
    })
}

pub fn set_clipboard_text(text: &str) -> bool {
    let w = wide(text);
    let byte_len = w.len() * 2;
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u16;
        if dst.is_null() {
            CloseClipboard();
            return false;
        }
        ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
        GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT, hmem as _);
        CloseClipboard();
        true
    }
}

pub fn set_clipboard_image_from_png(path: &str) -> bool {
    let Ok(file) = File::open(path) else { return false };
    let mut decoder = png::Decoder::new(file);
    // Expand indexed/paletted and sub-8-bit PNGs to RGB/RGBA automatically
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let Ok(mut reader) = decoder.read_info() else { return false };
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let Ok(info) = reader.next_frame(&mut buf) else { return false };
    let w = info.width;
    let h = info.height;
    let data = &buf[..info.buffer_size()];

    let mut bih: BITMAPINFOHEADER = unsafe { std::mem::zeroed() };
    bih.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bih.biWidth = w as i32;
    bih.biHeight = h as i32; // bottom-up
    bih.biPlanes = 1;
    bih.biBitCount = 32;
    bih.biCompression = BI_RGB;
    bih.biSizeImage = w * h * 4;

    let total = std::mem::size_of::<BITMAPINFOHEADER>() + (w * h * 4) as usize;
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            CloseClipboard();
            return false;
        }
        ptr::copy_nonoverlapping(&bih as *const _ as *const u8, dst, std::mem::size_of::<BITMAPINFOHEADER>());
        let pix_dst = dst.add(std::mem::size_of::<BITMAPINFOHEADER>());

        let bpp = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Grayscale => 1,
            _ => {
                GlobalUnlock(hmem);
                CloseClipboard();
                return false;
            }
        };

        for y in 0..h as usize {
            let dst_y = h as usize - 1 - y;
            for x in 0..w as usize {
                let si = (y * w as usize + x) * bpp;
                let di = (dst_y * w as usize + x) * 4;
                let (r, g, b, a) = match bpp {
                    4 => (data[si], data[si + 1], data[si + 2], data[si + 3]),
                    3 => (data[si], data[si + 1], data[si + 2], 255),
                    2 => (data[si], data[si], data[si], data[si + 1]),
                    _ => (data[si], data[si], data[si], 255),
                };
                *pix_dst.add(di) = b;
                *pix_dst.add(di + 1) = g;
                *pix_dst.add(di + 2) = r;
                *pix_dst.add(di + 3) = a;
            }
        }
        GlobalUnlock(hmem);
        SetClipboardData(CF_DIB, hmem as _);
        CloseClipboard();
        true
    }
}

pub fn set_clipboard_files(paths: &str) -> bool {
    let list: Vec<u16> = paths
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .flat_map(|s| OsStr::new(s).encode_wide().chain(std::iter::once(0)))
        .chain(std::iter::once(0))
        .collect();
    if list.len() <= 1 {
        return false;
    }
    let header_size = std::mem::size_of::<DROPFILES>();
    let total = header_size + list.len() * 2;
    let df = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };
    unsafe {
        if OpenClipboard(ptr::null_mut()) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            CloseClipboard();
            return false;
        }
        ptr::copy_nonoverlapping(&df as *const _ as *const u8, dst, header_size);
        ptr::copy_nonoverlapping(list.as_ptr() as *const u8, dst.add(header_size), list.len() * 2);
        GlobalUnlock(hmem);
        SetClipboardData(CF_HDROP, hmem as _);
        CloseClipboard();
        true
    }
}

pub fn send_ctrl_v() {
    let key = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let mut inputs = Vec::with_capacity(12);
    // Release any held modifiers (e.g. Shift after Shift+Enter) so Ctrl+V never turns into Ctrl+Shift+V
    unsafe {
        for vk in [VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_MENU, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_LCONTROL, VK_RCONTROL] {
            if (GetAsyncKeyState(vk as i32) as u16) & 0x8000 != 0 {
                inputs.push(key(vk, KEYEVENTF_KEYUP));
            }
        }
    }
    inputs.push(key(VK_CONTROL, 0));
    inputs.push(key(VK_V, 0));
    inputs.push(key(VK_V, KEYEVENTF_KEYUP));
    inputs.push(key(VK_CONTROL, KEYEVENTF_KEYUP));
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

pub fn open_url(url: &str) {
    if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("ftp://")) {
        return;
    }
    let op = wide("open");
    let target = wide(url);
    unsafe { ShellExecuteW(ptr::null_mut(), op.as_ptr(), target.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL) };
}

pub fn reveal_in_explorer(path: &str) {
    let clean = path.trim();
    if clean.is_empty() {
        return;
    }
    let op = wide("open");
    let exe = wide("explorer.exe");
    let arg = if Path::new(clean).is_dir() {
        wide(&format!("\"{clean}\""))
    } else {
        wide(&format!("/select,\"{clean}\""))
    };
    unsafe { ShellExecuteW(ptr::null_mut(), op.as_ptr(), exe.as_ptr(), arg.as_ptr(), ptr::null(), SW_SHOWNORMAL) };
}

fn foreground_app_info() -> (String, String, u32) {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return ("Unknown".to_string(), String::new(), 0);
    }
    let mut title = String::new();
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len > 0 {
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), len + 1) };
        if got > 0 {
            title = String::from_utf16_lossy(&buf[..got as usize]);
        }
    }

    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid != 0 {
        let hproc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if !hproc.is_null() {
            let mut buf = vec![0u16; 512];
            let mut size = buf.len() as u32;
            let ok = unsafe { QueryFullProcessImageNameW(hproc, 0, buf.as_mut_ptr(), &mut size) };
            unsafe { CloseHandle(hproc) };
            if ok != 0 && size > 0 {
                let full = String::from_utf16_lossy(&buf[..size as usize]);
                if let Some(stem) = Path::new(&full).file_stem().and_then(|s| s.to_str()) {
                    return (friendly_app_name(stem), title, pid);
                }
            }
        }
    }
    let fallback = if title.is_empty() { "Unknown".to_string() } else { title.clone() };
    (fallback, title, pid)
}

fn friendly_app_name(exe_stem: &str) -> String {
    match exe_stem.to_ascii_lowercase().as_str() {
        "code" => "VS Code",
        "devenv" => "Visual Studio",
        "chrome" => "Chrome",
        "msedge" => "Edge",
        "firefox" => "Firefox",
        "brave" => "Brave",
        "opera" => "Opera",
        "windowsterminal" => "Terminal",
        "powershell" | "pwsh" => "PowerShell",
        "cmd" => "CMD",
        "explorer" => "Explorer",
        "notepad" => "Notepad",
        "notepad++" => "Notepad++",
        "slack" => "Slack",
        "discord" => "Discord",
        "teams" | "ms-teams" => "Teams",
        "winword" => "Word",
        "excel" => "Excel",
        "outlook" | "olk" => "Outlook",
        "notion" => "Notion",
        "obsidian" => "Obsidian",
        "antigravity" => "Antigravity",
        "figma" => "Figma",
        "postman" => "Postman",
        _ => return exe_stem.to_string(),
    }
    .to_string()
}
