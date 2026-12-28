"""Event-driven clipboard monitor using Windows AddClipboardFormatListener.

Instead of polling every 500 ms, this creates a hidden native window that
receives WM_CLIPBOARDUPDATE messages the instant the clipboard changes.
Falls back to polling if the listener cannot be registered.
"""

import ctypes
import hashlib
import os
import threading
import time

import win32clipboard
import win32con
from ctypes import wintypes
from PySide6.QtCore import QObject, QAbstractNativeEventFilter, Signal
from PySide6.QtWidgets import QApplication

WM_CLIPBOARDUPDATE = 0x031D
HWND_MESSAGE = wintypes.HWND(-3)
ERROR_CLASS_ALREADY_EXISTS = 1410

LRESULT = ctypes.c_ssize_t
WNDPROC = ctypes.WINFUNCTYPE(LRESULT, wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)


class WNDCLASSEXW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.UINT),
        ("style", wintypes.UINT),
        ("lpfnWndProc", WNDPROC),
        ("cbClsExtra", ctypes.c_int),
        ("cbWndExtra", ctypes.c_int),
        ("hInstance", wintypes.HINSTANCE),
        ("hIcon", wintypes.HICON),
        ("hCursor", wintypes.HANDLE),
        ("hbrBackground", wintypes.HBRUSH),
        ("lpszMenuName", wintypes.LPCWSTR),
        ("lpszClassName", wintypes.LPCWSTR),
        ("hIconSm", wintypes.HICON),
    ]


_user32 = ctypes.WinDLL("user32", use_last_error=True)
_kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

_kernel32.GetModuleHandleW.argtypes = [wintypes.LPCWSTR]
_kernel32.GetModuleHandleW.restype = wintypes.HMODULE

_user32.DefWindowProcW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
_user32.DefWindowProcW.restype = LRESULT

_user32.RegisterClassExW.argtypes = [ctypes.POINTER(WNDCLASSEXW)]
_user32.RegisterClassExW.restype = wintypes.ATOM

_user32.CreateWindowExW.argtypes = [
    wintypes.DWORD, wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD,
    ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int,
    wintypes.HWND, wintypes.HMENU, wintypes.HINSTANCE, wintypes.LPVOID,
]
_user32.CreateWindowExW.restype = wintypes.HWND

_user32.DestroyWindow.argtypes = [wintypes.HWND]
_user32.DestroyWindow.restype = wintypes.BOOL

_user32.AddClipboardFormatListener.argtypes = [wintypes.HWND]
_user32.AddClipboardFormatListener.restype = wintypes.BOOL

_user32.RemoveClipboardFormatListener.argtypes = [wintypes.HWND]
_user32.RemoveClipboardFormatListener.restype = wintypes.BOOL

_user32.GetForegroundWindow.argtypes = []
_user32.GetForegroundWindow.restype = wintypes.HWND

_user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
_user32.GetWindowTextLengthW.restype = ctypes.c_int

_user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
_user32.GetWindowTextW.restype = ctypes.c_int


class ClipboardListener(QAbstractNativeEventFilter):
    """Native event filter that receives WM_CLIPBOARDUPDATE from a hidden window."""

    _CLASS_NAME = "CopyVaultClipListener"

    def __init__(self):
        super().__init__()
        self._hwnd = None
        self._wndproc_ref = None
        self._on_update = None

    def start(self, on_update):
        self._on_update = on_update
        self._create_listener_window()

    def _create_listener_window(self):
        hinst = _kernel32.GetModuleHandleW(None)

        # Keep a strong reference to the WNDPROC so it isn't GC'd
        self._wndproc_ref = WNDPROC(self._wndproc)

        wc = WNDCLASSEXW()
        wc.cbSize = ctypes.sizeof(WNDCLASSEXW)
        wc.lpfnWndProc = self._wndproc_ref
        wc.hInstance = hinst
        wc.lpszClassName = self._CLASS_NAME

        atom = _user32.RegisterClassExW(ctypes.byref(wc))
        if not atom:
            err = ctypes.get_last_error()
            if err != ERROR_CLASS_ALREADY_EXISTS:
                raise OSError(f"RegisterClassExW failed with error {err}")

        self._hwnd = _user32.CreateWindowExW(
            0, self._CLASS_NAME, self._CLASS_NAME, 0,
            0, 0, 0, 0,
            HWND_MESSAGE, None, hinst, None,
        )
        if not self._hwnd:
            raise OSError(f"CreateWindowExW failed with error {ctypes.get_last_error()}")

        if not _user32.AddClipboardFormatListener(self._hwnd):
            err = ctypes.get_last_error()
            _user32.DestroyWindow(self._hwnd)
            self._hwnd = None
            raise OSError(f"AddClipboardFormatListener failed with error {err}")

        # Install the native event filter so Qt delivers WM_CLIPBOARDUPDATE
        app = QApplication.instance()
        if app:
            app.installNativeEventFilter(self)

    def _wndproc(self, hwnd, msg, wparam, lparam):
        if msg == WM_CLIPBOARDUPDATE and self._on_update:
            self._on_update()
            return 0
        return _user32.DefWindowProcW(hwnd, msg, wparam, lparam)

    def nativeEventFilter(self, event_type, message):
        if bytes(event_type) not in (b"windows_generic_MSG", b"windows_dwm_MSG"):
            return False, 0
        if not self._hwnd:
            return False, 0
        msg = wintypes.MSG.from_address(int(message))
        if msg.hWnd == self._hwnd and msg.message == WM_CLIPBOARDUPDATE:
            if self._on_update:
                self._on_update()
            return True, 0
        return False, 0

    def stop(self):
        app = QApplication.instance()
        if app:
            try:
                app.removeNativeEventFilter(self)
            except Exception:
                pass
        if self._hwnd:
            try:
                _user32.RemoveClipboardFormatListener(self._hwnd)
                _user32.DestroyWindow(self._hwnd)
            except Exception:
                pass
            self._hwnd = None


class ClipboardMonitor(QObject):
    """High-level clipboard monitor.

    Uses the native listener when available; falls back to polling.
    Emits `item_captured(kind, content, preview, source_app)` on change.
    """

    item_captured = Signal(str, str, str, str)

    def __init__(self, interval=0.5):
        super().__init__()
        self.interval = interval
        self._callback = None
        self._last_marker = None
        self._running = False
        self._thread = None
        self._listener = None
        self._use_polling = False

    def start(self, callback=None):
        self._callback = callback
        self._running = True
        self._try_native_listener()
        if self._use_polling:
            self._thread = threading.Thread(target=self._poll_loop, daemon=True)
            self._thread.start()

    def _try_native_listener(self):
        try:
            self._listener = ClipboardListener()
            self._listener.start(self._on_native_update)
            self._use_polling = False
        except Exception:
            self._listener = None
            self._use_polling = True

    def _on_native_update(self):
        self._read_and_emit()

    def _poll_loop(self):
        while self._running:
            try:
                self._read_and_emit()
            except Exception:
                pass
            time.sleep(self.interval)

    def _read_and_emit(self):
        data = self._read_clipboard()
        if not data:
            return
        kind, content, preview = data
        digest_src = content if kind != "image" else preview
        digest = hashlib.sha256(digest_src.encode("utf-8", errors="ignore")).hexdigest()
        marker = f"{kind}:{digest}"
        if marker != self._last_marker:
            self._last_marker = marker
            source_app = self._source_app()
            self.item_captured.emit(kind, content, preview, source_app)
            if self._callback:
                self._callback(kind, content, preview, source_app)

    @staticmethod
    def _read_clipboard():
        opened = False
        for _ in range(3):
            try:
                win32clipboard.OpenClipboard()
                opened = True
                break
            except Exception:
                time.sleep(0.02)
        if not opened:
            return None
        try:
            if win32clipboard.IsClipboardFormatAvailable(win32con.CF_HDROP):
                files = [f for f in win32clipboard.GetClipboardData(win32con.CF_HDROP) if f]
                kind = "files"
                content = "\n".join(files)
                names = ", ".join(os.path.basename(f) for f in files[:3])
                preview = f"{len(files)} file(s): {names}"
                return kind, content, preview

            if win32clipboard.IsClipboardFormatAvailable(win32con.CF_UNICODETEXT):
                text = win32clipboard.GetClipboardData(win32con.CF_UNICODETEXT)
                kind = "text"
                content = text
                preview = text[:200].replace("\n", " ")
                return kind, content, preview

            if (
                win32clipboard.IsClipboardFormatAvailable(win32con.CF_BITMAP)
                or win32clipboard.IsClipboardFormatAvailable(win32con.CF_DIB)
            ):
                return "image", "", "Image (bitmap)"
        except Exception:
            return None
        finally:
            try:
                win32clipboard.CloseClipboard()
            except Exception:
                pass
        return None

    @staticmethod
    def _source_app():
        try:
            hwnd = _user32.GetForegroundWindow()
            length = _user32.GetWindowTextLengthW(hwnd)
            if length:
                buf = ctypes.create_unicode_buffer(length + 1)
                _user32.GetWindowTextW(hwnd, buf, length + 1)
                return buf.value or "Unknown"
        except Exception:
            pass
        return "Unknown"

    def stop(self):
        self._running = False
        if self._listener:
            self._listener.stop()
            self._listener = None
        if self._thread:
            self._thread.join(timeout=2.0)
            self._thread = None
