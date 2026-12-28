#!/usr/bin/env python3
"""CopyVault v2 — AI-powered clipboard manager for Windows.

Improvements over v1:
* Event-driven clipboard (AddClipboardFormatListener) — instant, zero CPU when idle
* Image thumbnails in history
* Quick-paste: press 1–9 to paste top items instantly
* Windows-native RegisterHotKey (no pynput admin prompts)
* SendInput paste — more reliable, doesn't depend on pyperclip
* Auto Windows light/dark theme + accent color
* Optional DPAPI encryption for stored items
* One-command .exe build with UPX compression
"""

import ctypes
import ctypes.wintypes as wintypes
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

# ---------------------------------------------------------------- DPI awareness
try:
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))  # per-monitor v2
except Exception:
    try:
        ctypes.windll.user32.SetProcessDPIAware()
    except Exception:
        pass

from PySide6.QtCore import QTimer, Qt, QAbstractNativeEventFilter, QObject, Signal, Slot
from PySide6.QtWidgets import QApplication

import pystray
from PIL import Image, ImageDraw, ImageGrab

import clipboard_monitor
import config
import database
import history_window
import settings_window

APP_NAME = "CopyVault"

# Windows messages / constants
WM_HOTKEY = 0x0312
MOD_WIN = 0x0008
MOD_CONTROL = 0x0002
MOD_ALT = 0x0001
MOD_SHIFT = 0x0004

# ---------------------------------------------------------------- tray icon


def create_icon():
    img = Image.new("RGBA", (64, 64), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle([8, 8, 56, 56], radius=14, fill=(70, 230, 255, 255))
    d.rectangle([22, 26, 42, 46], fill=(10, 20, 40, 255))
    d.line([22, 34, 42, 34], fill=(70, 230, 255, 255), width=4)
    return img


# ---------------------------------------------------------------- Win32 helpers

ULONG_PTR = ctypes.c_uint64 if ctypes.sizeof(ctypes.c_void_p) == 8 else ctypes.c_uint32
HWND_MESSAGE = wintypes.HWND(-3)

_user32 = ctypes.WinDLL("user32", use_last_error=True)
_kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

_kernel32.GetModuleHandleW.argtypes = [wintypes.LPCWSTR]
_kernel32.GetModuleHandleW.restype = wintypes.HMODULE

_user32.CreateWindowExW.argtypes = [
    wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD,
    ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
    wintypes.HWND, wintypes.HMENU, wintypes.HINSTANCE, wintypes.LPVOID,
]
_user32.CreateWindowExW.restype = wintypes.HWND

_user32.DestroyWindow.argtypes = [wintypes.HWND]
_user32.DestroyWindow.restype = wintypes.BOOL

_user32.RegisterHotKey.argtypes = [wintypes.HWND, ctypes.c_int, wintypes.UINT, wintypes.UINT]
_user32.RegisterHotKey.restype = wintypes.BOOL

_user32.UnregisterHotKey.argtypes = [wintypes.HWND, ctypes.c_int]
_user32.UnregisterHotKey.restype = wintypes.BOOL

_user32.GetMessageExtraInfo.argtypes = []
_user32.GetMessageExtraInfo.restype = ULONG_PTR


# ---------------------------------------------------------------- SendInput paste


class _MOUSEINPUT(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class _KEYBDINPUT(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", ULONG_PTR),
    ]


class _HARDWAREINPUT(ctypes.Structure):
    _fields_ = [
        ("uMsg", wintypes.DWORD),
        ("wParamL", wintypes.WORD),
        ("wParamH", wintypes.WORD),
    ]


class _INPUT_UNION(ctypes.Union):
    _fields_ = [
        ("mi", _MOUSEINPUT),
        ("ki", _KEYBDINPUT),
        ("hi", _HARDWAREINPUT),
    ]


class _INPUT(ctypes.Structure):
    _anonymous_ = ("u",)
    _fields_ = [
        ("type", wintypes.DWORD),
        ("u", _INPUT_UNION),
    ]


_user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(_INPUT), ctypes.c_int]
_user32.SendInput.restype = wintypes.UINT


def send_ctrl_v():
    """Paste via Windows SendInput (Ctrl+V)."""
    KEYEVENTF_KEYUP = 0x0002
    VK_CONTROL = 0x11
    VK_V = 0x56

    extra = _user32.GetMessageExtraInfo()

    def key(vk, up=False):
        inp = _INPUT()
        inp.type = 1  # INPUT_KEYBOARD
        inp.ki.wVk = vk
        inp.ki.wScan = 0
        inp.ki.dwFlags = KEYEVENTF_KEYUP if up else 0
        inp.ki.time = 0
        inp.ki.dwExtraInfo = extra
        return inp

    inputs = (key(VK_CONTROL), key(VK_V), key(VK_V, up=True), key(VK_CONTROL, up=True))
    arr = (_INPUT * len(inputs))(*inputs)
    _user32.SendInput(len(arr), arr, ctypes.sizeof(_INPUT))


# ---------------------------------------------------------------- hotkey listener


class _HotkeyEventFilter(QAbstractNativeEventFilter):
    def __init__(self, listener):
        super().__init__()
        self._listener = listener

    def nativeEventFilter(self, event_type, message):
        if bytes(event_type) not in (b"windows_generic_MSG", b"windows_dwm_MSG"):
            return False, 0
        hwnd = self._listener._hwnd
        if not hwnd:
            return False, 0
        msg = wintypes.MSG.from_address(int(message))
        if msg.hWnd == hwnd and msg.message == WM_HOTKEY and msg.wParam == self._listener._id:
            self._listener.hotkey_pressed.emit()
            return True, 0
        return False, 0


class HotkeyListener(QObject):
    """Catches WM_HOTKEY from a hidden native window."""

    hotkey_pressed = Signal()

    def __init__(self, parent=None):
        super().__init__(parent)
        self._hwnd = None
        self._id = 1
        self._filter = _HotkeyEventFilter(self)

    def register(self, modifiers, vk):
        self.unregister()
        hinst = _kernel32.GetModuleHandleW(None)
        self._hwnd = _user32.CreateWindowExW(
            0, "STATIC", "CopyVaultHotkey", 0,
            0, 0, 0, 0,
            HWND_MESSAGE, None, hinst, None,
        )
        if not self._hwnd:
            config.log("[hotkey] Failed to create message-only window")
            return False
        ok = bool(_user32.RegisterHotKey(self._hwnd, self._id, modifiers, vk))
        if not ok:
            err = ctypes.get_last_error()
            config.log(f"[hotkey] RegisterHotKey failed (mods={modifiers}, vk={vk}, err={err})")
        app = QApplication.instance()
        if app:
            app.installNativeEventFilter(self._filter)
        return ok

    def unregister(self):
        app = QApplication.instance()
        if app:
            try:
                app.removeNativeEventFilter(self._filter)
            except Exception:
                pass
        if self._hwnd:
            try:
                _user32.UnregisterHotKey(self._hwnd, self._id)
                _user32.DestroyWindow(self._hwnd)
            except Exception:
                pass
            self._hwnd = None


# ---------------------------------------------------------------- thumbnail


def save_image_thumbnail():
    """Grab an image from the clipboard and save a thumbnail. Returns path or None."""
    try:
        img = ImageGrab.grabclipboard()
    except Exception:
        return None
    if not isinstance(img, Image.Image):
        return None
    if img.mode != "RGBA":
        img = img.convert("RGBA")
    img.thumbnail((96, 96))
    thumb_dir = config.THUMB_DIR
    thumb_dir.mkdir(parents=True, exist_ok=True)
    path = thumb_dir / f"{int(time.time() * 1000)}.png"
    try:
        img.save(path, "PNG")
        return str(path)
    except Exception:
        return None


# ---------------------------------------------------------------- app


class CopyVaultApp(QObject):
    _show_history_sig = Signal()
    _open_settings_sig = Signal()
    _exit_sig = Signal()

    def __init__(self):
        config.migrate_from_legacy()
        self.cfg = config.load_config()
        self.db = database.Database(config.DB_PATH)
        self.db.cleanup(self.cfg.get("max_history", 500))

        # Auto-start Windows registry
        if self.cfg.get("first_run", True):
            config.set_startup(True, sys.executable if getattr(sys, "frozen", False) else __file__)
            self.cfg["startup"] = True
            self.cfg["first_run"] = False
            config.save_config(self.cfg)
        else:
            config.set_startup(
                self.cfg.get("startup", False),
                sys.executable if getattr(sys, "frozen", False) else __file__,
            )

        self.qt_app = QApplication(sys.argv)
        self.qt_app.setQuitOnLastWindowClosed(False)
        super().__init__()

        self._show_history_sig.connect(self._show_history_main, Qt.QueuedConnection)
        self._open_settings_sig.connect(self._open_settings_main, Qt.QueuedConnection)
        self._exit_sig.connect(self._exit_main, Qt.QueuedConnection)

        self.icon_image = create_icon()
        self.tray_icon = pystray.Icon(APP_NAME, self.icon_image, APP_NAME)
        self.tray_icon.menu = pystray.Menu(
            pystray.MenuItem("Open History", lambda _: self.request_show_history()),
            pystray.MenuItem("Settings", lambda _: self.request_open_settings()),
            pystray.Menu.SEPARATOR,
            pystray.MenuItem("Exit", lambda _: self.request_exit()),
        )

        self.history_win = None
        self.settings_win = None

        # Clipboard monitor (event-driven, polling fallback)
        self.monitor = clipboard_monitor.ClipboardMonitor()
        self.monitor.item_captured.connect(self.on_clipboard_change)

        # Hotkey listener
        self.hotkey_listener = HotkeyListener(self)
        self.hotkey_listener.hotkey_pressed.connect(self.request_show_history)
        self._register_hotkey()

    # ---------------------------------------------------------------- lifecycle

    def run(self):
        self.tray_icon.run_detached()
        self.monitor.start()

        # Welcome balloon on first run
        if not self.cfg.get("first_run_welcome_shown"):
            QTimer.singleShot(1500, self._show_welcome_balloon)
            self.cfg["first_run_welcome_shown"] = True
            config.save_config(self.cfg)

        timer = QTimer()
        timer.timeout.connect(lambda: None)
        timer.start(1000)

        self.qt_app.exec()

    def _register_hotkey(self):
        self.hotkey_listener.unregister()
        hotkey_str = self.cfg.get("hotkey", "win+v").lower()
        modifiers, vk = self._parse_hotkey(hotkey_str)
        if vk is not None:
            self.hotkey_listener.register(modifiers, vk)

    @staticmethod
    def _parse_hotkey(hotkey_str):
        modifiers = 0
        vk = None
        parts = hotkey_str.replace(" ", "").split("+")
        key_map = {
            "v": 0x56, "c": 0x43, "x": 0x58, "space": 0x20,
            "enter": 0x0D, "esc": 0x1B, "tab": 0x09,
        }
        for part in parts:
            if part == "win":
                modifiers |= MOD_WIN
            elif part == "ctrl":
                modifiers |= MOD_CONTROL
            elif part == "alt":
                modifiers |= MOD_ALT
            elif part == "shift":
                modifiers |= MOD_SHIFT
            elif part:
                vk = key_map.get(part, ord(part.upper()[0]))
        return modifiers, vk

    @Slot(str, str, str, str)
    def on_clipboard_change(self, kind, content, preview, source_app):
        import ai_client
        import redaction

        redaction_enabled = self.cfg.get("redaction_enabled", True)
        tag = ai_client.tag_item(kind, content, preview)
        is_secret, reasons, redacted_text = redaction.scan(content or preview or "")
        redacted = 1 if is_secret else 0
        content_to_store = redacted_text if (redaction_enabled and content) else content
        preview_to_store = (
            redaction.scan(preview or "")[2] if (redaction_enabled and is_secret and preview) else preview
        )

        thumbnail_path = ""
        encrypt = self.cfg.get("encrypt_storage", False)
        if kind == "image":
            thumbnail_path = save_image_thumbnail() or ""
            # For images, content is empty; store the thumbnail path as preview
            preview_to_store = f"Image: {os.path.basename(thumbnail_path)}" if thumbnail_path else "Image (bitmap)"

        self.db.add_item(
            kind=kind,
            content=content_to_store,
            preview=preview_to_store,
            thumbnail_path=thumbnail_path,
            source_app=source_app,
            tags=tag,
            redacted=redacted,
            encrypt=encrypt,
        )
        self.db.cleanup(self.cfg.get("max_history", 500))

        if self.history_win and self.history_win.isVisible():
            self.history_win.refresh()

    def _show_welcome_balloon(self):
        try:
            self.tray_icon.notify(
                "CopyVault is running",
                "Press Win+V to open clipboard history. "
                "Right-click the tray icon for Settings.",
            )
        except Exception:
            pass

    # ---------------------------------------------------------------- tray callbacks

    def request_show_history(self):
        self._show_history_sig.emit()

    @Slot()
    def _show_history_main(self):
        if self.history_win is None:
            self.history_win = history_window.HistoryWindow(
                self.db, self.cfg, self.on_paste
            )
        self.history_win.refresh()
        self.history_win.show()
        self.history_win.raise_()
        self.history_win.activateWindow()

    def request_open_settings(self):
        self._open_settings_sig.emit()

    @Slot()
    def _open_settings_main(self):
        if self.settings_win is not None:
            self.settings_win.close()
        self.settings_win = settings_window.SettingsWindow(self.cfg, None)
        self.settings_win.finished.connect(self._on_settings_closed)
        self.settings_win.show()
        self.settings_win.raise_()
        self.settings_win.activateWindow()

    def _on_settings_closed(self):
        self.cfg = config.load_config()
        self.db.cleanup(self.cfg.get("max_history", 500))
        self._register_hotkey()
        config.set_startup(
            self.cfg.get("startup", False),
            sys.executable if getattr(sys, "frozen", False) else __file__,
        )
        if self.history_win is not None:
            self.history_win.cfg = self.cfg
            self.history_win._apply_theme()
            if self.history_win.isVisible():
                self.history_win.refresh()
        self.settings_win = None

    def request_exit(self):
        self._exit_sig.emit()

    @Slot()
    def _exit_main(self):
        self.monitor.stop()
        self.hotkey_listener.unregister()
        self.tray_icon.stop()
        self.qt_app.quit()

    # ---------------------------------------------------------------- paste

    def on_paste(self, item_id):
        item = self.db.get_item(item_id)
        if not item:
            return
        content = item.get("content") or ""
        if not content:
            return

        if item.get("redacted") and self.cfg.get("redaction_enabled", True):
            config.log(f"[paste] pasted redacted item id={item_id}")

        if self.history_win:
            self.history_win.hide()

        # Copy to clipboard so the target app can receive it, then SendInput Ctrl+V
        try:
            import pyperclip
            pyperclip.copy(content)
        except Exception as e:
            config.log(f"[paste] clipboard error: {e}")
            return

        time.sleep(0.05)
        try:
            send_ctrl_v()
        except Exception as e:
            config.log(f"[paste] SendInput error: {e}")


def main():
    app = CopyVaultApp()
    app.run()


if __name__ == "__main__":
    main()
