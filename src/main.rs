#![windows_subsystem = "windows"]

mod classifier;
mod config;
mod db;
mod dpapi;
mod win32;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{json, Value};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::windows::{WindowBuilderExtWindows, WindowExtWindows};
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

use crate::config::Config;
use crate::db::{ClipItem, Database};
use crate::win32::{CapturedClip, HostEvent, HotkeyStatus};

const UI_HTML: &str = include_str!("../ui/index.html");
const WIN_W: i32 = 940;
const WIN_H: i32 = 620;

enum UserEvent {
    ShowHistory,
    OpenSettings,
    PasteStackNext,
    TogglePause,
    ClearUnpinned,
    Exit,
    ClipboardCaptured(CapturedClip),
    TagUpdated(i64, String),
    Ipc(String),
}

#[derive(Deserialize)]
struct IpcMsg {
    id: Option<u64>,
    cmd: String,
    #[serde(default)]
    payload: Value,
}

struct AppState {
    db: Database,
    cfg: Config,
    hotkey_status: Arc<Mutex<HotkeyStatus>>,
    suppress_until: Option<Instant>,
    suppress_hash: String,
    paste_stack: Vec<i64>,
    visible: bool,
    keep_open: bool, // true while in Settings or Edit modal (prevents <select> focus-loss auto-hide)
    last_shown: Instant,
}

fn main() {
    // 1. Single-instance check (if already running, wakes existing popup & exits)
    let _mutex = match win32::acquire_single_instance() {
        Some(h) => h,
        None => return,
    };

    // 2. Load config & open SQLite DB (100% compatible with existing %APPDATA%\CopyVault)
    let mut cfg = config::load_config();
    if cfg.first_run {
        cfg.first_run = false;
        cfg.startup = true;
        let _ = config::save_config(&cfg);
    }
    config::set_startup(cfg.startup);

    let db = match Database::open(&config::db_path()) {
        Ok(d) => d,
        Err(e) => {
            config::log(&format!("[fatal] DB open failed: {e}"));
            return;
        }
    };
    db.cleanup(cfg.max_history);

    let hotkey_status = Arc::new(Mutex::new(HotkeyStatus {
        requested: cfg.hotkey.clone(),
        active: cfg.hotkey.clone(),
        conflict: false,
        error: String::new(),
    }));

    // 3. Build tao event loop + hidden frameless window + WebView2
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("CopyVault")
        .with_decorations(false)
        .with_transparent(false)
        .with_always_on_top(true)
        .with_skip_taskbar(true)
        .with_visible(false)
        .with_resizable(true)
        .with_inner_size(LogicalSize::new(WIN_W as f64, WIN_H as f64))
        .with_min_inner_size(LogicalSize::new(720.0, 460.0))
        .build(&event_loop)
        .expect("Failed to create window");

    let hwnd = window.hwnd();
    let resolved = config::resolved_theme(&cfg.theme);
    win32::apply_dwm_styling(hwnd, resolved != "light");

    // Remember whatever window the user was working in before WebView2 initializes
    win32::capture_foreground_target();
    let prev_fg = win32::last_foreground_target();

    let webview_dir = config::app_dir().join("webview");
    let _ = fs::create_dir_all(&webview_dir);
    let mut web_context = WebContext::new(Some(webview_dir));

    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_html(UI_HTML)
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ipc(req.body().to_string()));
        })
        .with_devtools(false)
        .build(&window)
        .expect("Failed to initialize WebView2");

    // WebView2 can briefly claim focus during creation even on a hidden window — give it right back
    window.set_visible(false);
    if prev_fg != 0 && prev_fg != hwnd {
        win32::set_window_foreground(prev_fg);
    }

    // 4. Start native Win32 host thread (clipboard listener, tray icon, global hotkey)
    let host_proxy = proxy.clone();
    win32::start_host_thread(
        cfg.hotkey.clone(),
        cfg.paused,
        hotkey_status.clone(),
        Arc::new(move |ev| {
            let ue = match ev {
                HostEvent::ClipboardChanged(c) => UserEvent::ClipboardCaptured(c),
                HostEvent::ShowHistory => UserEvent::ShowHistory,
                HostEvent::OpenSettings => UserEvent::OpenSettings,
                HostEvent::PasteStackNext => UserEvent::PasteStackNext,
                HostEvent::TogglePause => UserEvent::TogglePause,
                HostEvent::ClearUnpinned => UserEvent::ClearUnpinned,
                HostEvent::Exit => UserEvent::Exit,
            };
            let _ = host_proxy.send_event(ue);
        }),
    );

    let mut state = AppState {
        db,
        cfg,
        hotkey_status,
        suppress_until: None,
        suppress_hash: String::new(),
        paste_stack: Vec::new(),
        visible: false,
        keep_open: false,
        last_shown: Instant::now(),
    };

    let ui_ready = Arc::new(AtomicBool::new(false));
    let _start_hidden_flag = std::env::args().any(|a| a == "--show");
    if _start_hidden_flag {
        let _ = proxy.send_event(UserEvent::ShowHistory);
    }

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) => {}

            Event::WindowEvent { event: win_ev, .. } => match win_ev {
                WindowEvent::CloseRequested => {
                    hide_window(&window, &mut state);
                }
                WindowEvent::Focused(false) => {
                    // Brief grace period + suppress while in Settings/Edit so native <select> popups don't dismiss the window
                    if state.visible
                        && !state.keep_open
                        && state.cfg.auto_hide
                        && state.last_shown.elapsed() > Duration::from_millis(220)
                    {
                        hide_window(&window, &mut state);
                    }
                }
                _ => {}
            },

            Event::UserEvent(ue) => match ue {
                UserEvent::ShowHistory => {
                    if state.visible {
                        hide_window(&window, &mut state);
                    } else {
                        show_window(&window, hwnd, &webview, &mut state, "history");
                    }
                }
                UserEvent::OpenSettings => {
                    show_window(&window, hwnd, &webview, &mut state, "settings");
                }
                UserEvent::PasteStackNext => {
                    if let Some(next_id) = state.paste_stack.first().copied() {
                        state.paste_stack.remove(0);
                        paste_item_by_id(&window, &mut state, next_id, false, None);
                        push_state(&webview, &state);
                    }
                }
                UserEvent::TogglePause => {
                    state.cfg.paused = !state.cfg.paused;
                    let _ = config::save_config(&state.cfg);
                    win32::update_tray_paused(state.cfg.paused);
                    if ui_ready.load(Ordering::SeqCst) {
                        push_state(&webview, &state);
                    }
                }
                UserEvent::ClearUnpinned => {
                    let _ = state.db.clear_unpinned();
                    state.paste_stack.clear();
                    if ui_ready.load(Ordering::SeqCst) {
                        push_items_refresh(&webview, &state);
                    }
                }
                UserEvent::Exit => {
                    win32::shutdown_host();
                    *control_flow = ControlFlow::Exit;
                }
                UserEvent::ClipboardCaptured(clip) => {
                    if state.cfg.paused {
                        return;
                    }
                    // Ignore clips originating from CopyVault's own visible window (never by title,
                    // so copying inside a folder named "CopyVault" in Explorer still works!)
                    if state.visible && clip.source_pid == std::process::id() {
                        return;
                    }
                    let app_l = clip.source_app.to_ascii_lowercase();
                    let title_l = clip.window_title.to_ascii_lowercase();
                    if state
                        .cfg
                        .ignored_apps
                        .iter()
                        .any(|ig| {
                            let ig = ig.trim().to_ascii_lowercase();
                            !ig.is_empty() && (app_l.contains(&ig) || title_l.contains(&ig))
                        })
                    {
                        return;
                    }

                    let hash_bytes: Vec<u8> = if clip.kind == "image" && !clip.image_path.is_empty() {
                        fs::read(&clip.image_path).unwrap_or_else(|_| clip.preview.as_bytes().to_vec())
                    } else {
                        clip.content.as_bytes().to_vec()
                    };
                    let hash = Database::hash_content(&clip.kind, &hash_bytes);

                    // Suppress self-paste echo
                    if let Some(until) = state.suppress_until {
                        if Instant::now() < until && hash == state.suppress_hash {
                            return;
                        }
                    }

                    let cls = classifier::classify(&clip.kind, &clip.content, &clip.preview);
                    let store_content = if state.cfg.mask_on_paste && cls.is_secret && !clip.content.is_empty() {
                        cls.redacted_text.clone()
                    } else {
                        clip.content.clone()
                    };
                    let store_preview = if state.cfg.redaction_enabled && cls.is_secret && cls.tag == "Secret" {
                        classifier::scan_secrets(&clip.preview).2
                    } else {
                        clip.preview.clone()
                    };

                    if let Ok(id) = state.db.add_or_bump(
                        &clip.kind,
                        &store_content,
                        &store_preview,
                        &clip.image_path,
                        &clip.image_path,
                        clip.image_w,
                        clip.image_h,
                        clip.size_bytes,
                        &clip.source_app,
                        &cls.tag,
                        cls.is_secret,
                        state.cfg.encrypt_storage,
                        &hash,
                    ) {
                        state.db.cleanup(state.cfg.max_history);

                        // Optional async Ollama refinement (never blocks clipboard capture or UI)
                        if state.cfg.ollama_enabled && clip.kind == "text" {
                            let cfg_c = state.cfg.clone();
                            let kind_c = clip.kind.clone();
                            let prev_c = clip.preview.clone();
                            let p_tag = proxy.clone();
                            std::thread::spawn(move || {
                                if let Some(ai_tag) = classifier::ollama_tag(&kind_c, &prev_c, &cfg_c) {
                                    let _ = p_tag.send_event(UserEvent::TagUpdated(id, ai_tag));
                                }
                            });
                        }

                        if ui_ready.load(Ordering::SeqCst) && state.visible {
                            push_items_refresh(&webview, &state);
                        }
                    }
                }
                UserEvent::TagUpdated(id, tag) => {
                    state.db.update_tag(id, &tag);
                    if ui_ready.load(Ordering::SeqCst) && state.visible {
                        push_items_refresh(&webview, &state);
                    }
                }
                UserEvent::Ipc(raw) => {
                    let Ok(msg) = serde_json::from_str::<IpcMsg>(&raw) else {
                        config::log(&format!("[ipc] invalid json: {raw}"));
                        return;
                    };
                    if msg.cmd == "jsError" {
                        config::log(&format!("[js] {}", msg.payload));
                        return;
                    }
                    if msg.cmd == "ready" {
                        ui_ready.store(true, Ordering::SeqCst);
                    }
                    let resp = handle_ipc(&window, hwnd, &webview, &mut state, &msg);
                    if let Some(req_id) = msg.id {
                        send_reply(&webview, req_id, &resp);
                    }
                }
            },
            _ => {}
        }
    });
}

fn show_window(
    window: &tao::window::Window,
    hwnd: isize,
    webview: &wry::WebView,
    state: &mut AppState,
    view: &str,
) {
    win32::capture_foreground_target();
    let dark = config::resolved_theme(&state.cfg.theme) != "light";
    win32::apply_dwm_styling(hwnd, dark);

    let size = window.outer_size();
    let w = if size.width > 100 { size.width as i32 } else { WIN_W };
    let h = if size.height > 100 { size.height as i32 } else { WIN_H };
    win32::position_popup(hwnd, w, h, &state.cfg.popup_position);

    window.set_visible(true);
    window.set_focus();
    win32::set_window_foreground(hwnd);
    state.visible = true;
    state.last_shown = Instant::now();

    let payload = json!({
        "view": view,
        "meta": meta_json(state),
    });
    eval_event(webview, "onShow", &payload);
}

fn hide_window(window: &tao::window::Window, state: &mut AppState) {
    window.set_visible(false);
    state.visible = false;
}

fn push_state(webview: &wry::WebView, state: &AppState) {
    eval_event(webview, "onMeta", &meta_json(state));
}

fn push_items_refresh(webview: &wry::WebView, state: &AppState) {
    eval_event(webview, "onRefresh", &json!({ "meta": meta_json(state) }));
}

fn meta_json(state: &AppState) -> Value {
    let hk = state.hotkey_status.lock().unwrap().clone();
    let stats = state.db.stats();
    json!({
        "config": state.cfg,
        "resolvedTheme": config::resolved_theme(&state.cfg.theme),
        "accent": config::windows_accent_hex(),
        "hotkeyStatus": {
            "requested": hk.requested,
            "active": hk.active,
            "conflict": hk.conflict,
            "error": hk.error,
        },
        "pasteStack": state.paste_stack,
        "stats": stats,
        "appDir": config::app_dir().to_string_lossy().to_string(),
    })
}

fn handle_ipc(
    window: &tao::window::Window,
    hwnd: isize,
    webview: &wry::WebView,
    state: &mut AppState,
    msg: &IpcMsg,
) -> Value {
    match msg.cmd.as_str() {
        "ready" => meta_json(state),

        "list" => {
            let search = msg.payload.get("search").and_then(|v| v.as_str()).unwrap_or("");
            let category = msg.payload.get("category").and_then(|v| v.as_str()).unwrap_or("all");
            let limit = msg.payload.get("limit").and_then(|v| v.as_u64()).unwrap_or(250) as usize;
            let items = state.db.get_items(search, category, limit).unwrap_or_default();
            let stats = state.db.stats();
            json!({
                "items": items.into_iter().map(item_to_json).collect::<Vec<_>>(),
                "stats": stats,
                "pasteStack": state.paste_stack,
            })
        }

        "getImageData" => {
            let path = msg.payload.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if path.is_empty() || !Path::new(path).exists() {
                return json!({ "dataUrl": Value::Null });
            }
            match fs::read(path) {
                Ok(bytes) => {
                    let b64 = dpapi::b64_encode(&bytes);
                    json!({ "dataUrl": format!("data:image/png;base64,{b64}") })
                }
                Err(_) => json!({ "dataUrl": Value::Null }),
            }
        }

        "paste" => {
            let id = msg.payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let plain = msg.payload.get("plain").and_then(|v| v.as_bool()).unwrap_or(false);
            let override_text = msg.payload.get("text").and_then(|v| v.as_str()).map(|s| s.to_string());
            let ok = paste_item_by_id(window, state, id, plain, override_text);
            json!({ "ok": ok })
        }

        "pasteText" => {
            let text = msg.payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if text.is_empty() {
                return json!({ "ok": false });
            }
            set_suppress(state, "text", text.as_bytes());
            let ok = win32::set_clipboard_text(text);
            let target = win32::last_foreground_target();
            hide_window(window, state);
            if ok {
                std::thread::spawn(move || win32::restore_focus_and_paste(target));
            }
            json!({ "ok": ok })
        }

        "copyOnly" => {
            let id = msg.payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let override_text = msg.payload.get("text").and_then(|v| v.as_str());
            if let Some(txt) = override_text {
                set_suppress(state, "text", txt.as_bytes());
                return json!({ "ok": win32::set_clipboard_text(txt) });
            }
            if let Ok(Some(item)) = state.db.get_item(id) {
                return json!({ "ok": write_item_to_clipboard(state, &item, false) });
            }
            json!({ "ok": false })
        }

        "togglePin" => {
            let id = msg.payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let pinned = state.db.toggle_pin(id).unwrap_or(false);
            json!({ "pinned": pinned })
        }

        "delete" => {
            let id = msg.payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let _ = state.db.delete_item(id);
            state.paste_stack.retain(|x| *x != id);
            json!({ "ok": true })
        }

        "editItem" => {
            let id = msg.payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let content = msg.payload.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let tags = msg.payload.get("tags").and_then(|v| v.as_str()).unwrap_or("Plain Text");
            let res = state.db.update_item(id, content, tags, state.cfg.encrypt_storage);
            json!({ "ok": res.is_ok(), "error": res.err() })
        }

        "toggleStack" => {
            let id = msg.payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let added = if let Some(pos) = state.paste_stack.iter().position(|x| *x == id) {
                state.paste_stack.remove(pos);
                false
            } else {
                state.paste_stack.push(id);
                true
            };
            json!({ "added": added, "pasteStack": state.paste_stack })
        }

        "clearStack" => {
            state.paste_stack.clear();
            json!({ "pasteStack": state.paste_stack })
        }

        "getStackItems" => {
            let items = state.db.get_items_by_ids(&state.paste_stack);
            json!({
                "items": items.into_iter().map(item_to_json).collect::<Vec<_>>(),
                "pasteStack": state.paste_stack,
            })
        }

        "setKeepOpen" => {
            state.keep_open = msg.payload.get("keep").and_then(|v| v.as_bool()).unwrap_or(false);
            json!({ "ok": true })
        }

        "pasteNextStack" => {
            if let Some(next_id) = state.paste_stack.first().copied() {
                state.paste_stack.remove(0);
                let ok = paste_item_by_id(window, state, next_id, false, None);
                json!({ "ok": ok, "pasteStack": state.paste_stack })
            } else {
                json!({ "ok": false, "pasteStack": state.paste_stack })
            }
        }

        "openUrl" => {
            if let Some(url) = msg.payload.get("url").and_then(|v| v.as_str()) {
                win32::open_url(url);
            }
            json!({ "ok": true })
        }

        "revealFile" => {
            if let Some(path) = msg.payload.get("path").and_then(|v| v.as_str()) {
                win32::reveal_in_explorer(path);
            }
            json!({ "ok": true })
        }

        "checkFiles" => {
            let raw = msg.payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let list: Vec<Value> = raw
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| {
                    let exists = Path::new(p).exists();
                    let is_dir = exists && Path::new(p).is_dir();
                    json!({ "path": p, "exists": exists, "isDir": is_dir })
                })
                .collect();
            json!({ "files": list })
        }

        "saveConfig" => {
            if let Ok(mut next) = serde_json::from_value::<Config>(msg.payload.clone()) {
                let hk_changed = next.hotkey.trim().to_ascii_lowercase() != state.cfg.hotkey.trim().to_ascii_lowercase();
                next.first_run = false;
                if config::save_config(&next).is_ok() {
                    config::set_startup(next.startup);
                    win32::update_tray_paused(next.paused);
                    state.db.cleanup(next.max_history);
                    let dark = config::resolved_theme(&next.theme) != "light";
                    win32::apply_dwm_styling(hwnd, dark);
                    if hk_changed {
                        win32::reload_hotkey(&next.hotkey);
                    }
                    state.cfg = next;
                    return json!({ "ok": true, "meta": meta_json(state) });
                }
            }
            json!({ "ok": false })
        }

        "togglePause" => {
            state.cfg.paused = !state.cfg.paused;
            let _ = config::save_config(&state.cfg);
            win32::update_tray_paused(state.cfg.paused);
            push_state(webview, state);
            json!({ "paused": state.cfg.paused })
        }

        "clearUnpinned" => {
            let deleted = state.db.clear_unpinned().unwrap_or(0);
            state.paste_stack.clear();
            json!({ "deleted": deleted })
        }

        "clearAll" => {
            let deleted = state.db.clear_all().unwrap_or(0);
            state.paste_stack.clear();
            json!({ "deleted": deleted })
        }

        "exportJson" => match state.db.export_json() {
            Ok(path) => json!({ "ok": true, "path": path }),
            Err(e) => json!({ "ok": false, "error": e }),
        },

        "importJson" => {
            let path = msg.payload.get("path").and_then(|v| v.as_str()).unwrap_or("");
            match state.db.import_json(path, state.cfg.encrypt_storage) {
                Ok(count) => json!({ "ok": true, "count": count }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }

        "openAppDir" => {
            win32::reveal_in_explorer(&config::app_dir().to_string_lossy());
            json!({ "ok": true })
        }

        "hide" => {
            hide_window(window, state);
            json!({ "ok": true })
        }

        "quit" => {
            win32::shutdown_host();
            std::process::exit(0);
        }

        _ => json!({ "error": "unknown command" }),
    }
}

fn paste_item_by_id(
    window: &tao::window::Window,
    state: &mut AppState,
    id: i64,
    _plain: bool,
    override_text: Option<String>,
) -> bool {
    let Ok(Some(item)) = state.db.get_item(id) else {
        return false;
    };
    let ok = if let Some(txt) = override_text {
        set_suppress(state, "text", txt.as_bytes());
        win32::set_clipboard_text(&txt)
    } else {
        write_item_to_clipboard(state, &item, _plain)
    };
    if !ok {
        return false;
    }
    state.db.record_paste(id);
    let target = win32::last_foreground_target();
    hide_window(window, state);
    std::thread::spawn(move || win32::restore_focus_and_paste(target));
    true
}

fn write_item_to_clipboard(state: &mut AppState, item: &ClipItem, plain: bool) -> bool {
    match item.kind.as_str() {
        "image" => {
            let p = if !item.image_path.is_empty() {
                &item.image_path
            } else {
                &item.thumbnail_path
            };
            if let Ok(bytes) = fs::read(p) {
                set_suppress(state, "image", &bytes);
            }
            win32::set_clipboard_image_from_png(p)
        }
        "files" => {
            set_suppress(state, "files", item.content.as_bytes());
            win32::set_clipboard_files(&item.content)
        }
        _ => {
            let content = if plain {
                item.content.replace("\r\n", "\n").trim().to_string()
            } else {
                item.content.clone()
            };
            set_suppress(state, "text", content.as_bytes());
            win32::set_clipboard_text(&content)
        }
    }
}

fn set_suppress(state: &mut AppState, kind: &str, data: &[u8]) {
    state.suppress_hash = Database::hash_content(kind, data);
    state.suppress_until = Some(Instant::now() + Duration::from_millis(1200));
}

fn item_to_json(it: ClipItem) -> Value {
    let secret_reasons: Vec<&'static str> = if it.redacted {
        classifier::scan_secrets(&it.content).1
    } else {
        Vec::new()
    };
    json!({
        "id": it.id,
        "kind": it.kind,
        "content": it.content,
        "preview": it.preview,
        "thumbnailPath": it.thumbnail_path,
        "imagePath": it.image_path,
        "imageW": it.image_w,
        "imageH": it.image_h,
        "sizeBytes": it.size_bytes,
        "sourceApp": it.source_app,
        "timestamp": it.timestamp,
        "tags": it.tags,
        "pinned": it.pinned,
        "redacted": it.redacted,
        "encrypted": it.encrypted,
        "pasteCount": it.paste_count,
        "secretReasons": secret_reasons,
    })
}

fn send_reply(webview: &wry::WebView, req_id: u64, data: &Value) {
    if let Ok(json_str) = serde_json::to_string(data) {
        let script = format!("window.__cvResolve({req_id},{json_str});");
        if let Err(e) = webview.evaluate_script(&script) {
            config::log(&format!("[eval] send_reply failed: {e}"));
        }
    }
}

fn eval_event(webview: &wry::WebView, name: &str, data: &Value) {
    if let Ok(json_str) = serde_json::to_string(data) {
        let script = format!("window.__cvEvent({name:?},{json_str});");
        if let Err(e) = webview.evaluate_script(&script) {
            config::log(&format!("[eval] eval_event {name} failed: {e}"));
        }
    }
}
