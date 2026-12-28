"""User configuration stored under %APPDATA%\\CopyVault.

Handles config persistence, Windows startup registry, theme/accent detection,
and optional DPAPI encryption for stored clipboard items.
"""

import json
import os
import shutil
import sys
import winreg
from pathlib import Path

try:
    import win32crypt
except Exception:  # pragma: no cover - win32crypt is part of pywin32
    win32crypt = None

APP_NAME = "CopyVault"


def get_app_dir():
    appdata = os.environ.get("APPDATA") or str(Path.home())
    dir_path = Path(appdata) / APP_NAME
    dir_path.mkdir(parents=True, exist_ok=True)
    return dir_path


CONFIG_PATH = get_app_dir() / "config.json"
DB_PATH = get_app_dir() / "clipboard.db"
LOG_PATH = get_app_dir() / "copyvault.log"
THUMB_DIR = get_app_dir() / "thumbnails"
KEY_PATH = get_app_dir() / "key.bin"

THUMB_DIR.mkdir(parents=True, exist_ok=True)

DEFAULT_CONFIG = {
    "max_history": 500,
    "hotkey": "win+v",
    "theme": "windows",   # windows | light | dark
    "ollama_enabled": False,
    "ollama_url": "http://localhost:11434",
    "ollama_model": "llama3.2",
    "redaction_enabled": True,
    "startup": True,
    "smart_suggestions": True,
    "encrypt_storage": False,
    "first_run": True,
    "first_run_welcome_shown": False,
}


# ---------------------------------------------------------------- encryption

def _fernet_key():
    """Return a Fernet key, DPAPI-wrapped at rest (bound to this Windows user)."""
    if KEY_PATH.exists():
        wrapped = KEY_PATH.read_bytes()
    else:
        from cryptography.fernet import Fernet
        wrapped = Fernet.generate_key()
        if win32crypt is not None:
            try:
                result = win32crypt.CryptProtectData(
                    wrapped, "CopyVault", None, None, None, 1
                )
                wrapped = result[1] if isinstance(result, tuple) else result
            except Exception:
                pass
        KEY_PATH.write_bytes(wrapped)

    # Unwrap to obtain the usable Fernet key
    if win32crypt is not None:
        try:
            result = win32crypt.CryptUnprotectData(wrapped, None, None, None, 0)
            key = result[1] if isinstance(result, tuple) else result
            from cryptography.fernet import Fernet
            Fernet(key)  # validate
            return key
        except Exception:
            pass

    # Fallback: treat stored bytes as raw key
    from cryptography.fernet import Fernet
    try:
        Fernet(wrapped)
        return wrapped
    except Exception:
        return Fernet.generate_key()


def encrypt_data(plaintext: str):
    """Encrypt a string using Fernet (key DPAPI-bound at rest). Returns bytes."""
    from cryptography.fernet import Fernet
    f = Fernet(_fernet_key())
    return f.encrypt(plaintext.encode("utf-8"))


def decrypt_data(token_blob):
    """Decrypt data encrypted by encrypt_data. Returns str or None."""
    from cryptography.fernet import Fernet, InvalidToken
    try:
        f = Fernet(_fernet_key())
        return f.decrypt(token_blob).decode("utf-8")
    except (InvalidToken, Exception):
        return None


# ---------------------------------------------------------------- config

def load_config():
    if CONFIG_PATH.exists():
        try:
            with open(CONFIG_PATH, "r", encoding="utf-8") as f:
                data = json.load(f)
        except Exception:
            return dict(DEFAULT_CONFIG)
        cfg = dict(DEFAULT_CONFIG)
        cfg.update(data)
        return cfg
    return dict(DEFAULT_CONFIG)


def save_config(cfg):
    try:
        with open(CONFIG_PATH, "w", encoding="utf-8") as f:
            json.dump(cfg, f, indent=2)
    except Exception as e:  # pragma: no cover - best effort
        print(f"Failed to save config: {e}")


# ---------------------------------------------------------------- Windows startup

def set_startup(enabled, target_path=None):
    """Enable/disable running CopyVault at Windows user startup."""
    key_path = r"Software\Microsoft\Windows\CurrentVersion\Run"
    value_name = "CopyVault"
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key_path, 0, winreg.KEY_SET_VALUE) as reg_key:
            if enabled:
                if target_path is None:
                    if getattr(sys, "frozen", False):
                        target_path = sys.executable
                    else:
                        target_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "main.py")
                if os.path.splitext(target_path)[1].lower() == ".py":
                    exe = sys.executable
                    if os.path.basename(exe).lower() == "python.exe":
                        pythonw = os.path.join(os.path.dirname(exe), "pythonw.exe")
                        if os.path.exists(pythonw):
                            exe = pythonw
                    cmd = f'"{exe}" "{target_path}"'
                else:
                    cmd = f'"{target_path}"'
                winreg.SetValueEx(reg_key, value_name, 0, winreg.REG_SZ, cmd)
            else:
                try:
                    winreg.DeleteValue(reg_key, value_name)
                except FileNotFoundError:
                    pass
    except Exception as e:  # pragma: no cover
        print(f"Failed to set startup: {e}")


def is_startup_enabled():
    key_path = r"Software\Microsoft\Windows\CurrentVersion\Run"
    value_name = "CopyVault"
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, key_path, 0, winreg.KEY_READ) as reg_key:
            winreg.QueryValueEx(reg_key, value_name)
            return True
    except FileNotFoundError:
        return False
    except Exception:
        return False


# ---------------------------------------------------------------- Windows theme / accent

def get_windows_theme():
    """Detect Windows light/dark theme. Returns 'light' or 'dark'."""
    try:
        with winreg.OpenKey(
            winreg.HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        ) as key:
            val, _ = winreg.QueryValueEx(key, "AppsUseLightTheme")
            return "light" if val == 1 else "dark"
    except Exception:
        return "dark"


def get_windows_accent():
    """Read the Windows accent color. Returns a hex string like '#RRGGBB'."""
    try:
        with winreg.OpenKey(
            winreg.HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\DWM",
        ) as key:
            val, _ = winreg.QueryValueEx(key, "ColorizationColor")
            # ColorizationColor is 0xAARRGGBB
            bgr = val & 0xFFFFFF
            r = (bgr >> 16) & 0xFF
            g = (bgr >> 8) & 0xFF
            b = bgr & 0xFF
            return f"#{r:02x}{g:02x}{b:02x}"
    except Exception:
        return "#46e6ff"


def resolve_theme(theme_setting):
    """Resolve the effective theme string ('light' or 'dark')."""
    if theme_setting == "windows":
        return get_windows_theme()
    return theme_setting


# ---------------------------------------------------------------- migration

def migrate_from_legacy():
    """Move legacy %APPDATA%\\ClipboardCopilot data into %APPDATA%\\CopyVault and delete the old folder."""
    old_dir = Path(os.environ.get("APPDATA") or str(Path.home())) / "ClipboardCopilot"
    new_dir = get_app_dir()
    if not old_dir.exists():
        return
    new_dir.mkdir(parents=True, exist_ok=True)
    for item in old_dir.iterdir():
        target = new_dir / item.name
        if target.exists():
            if target.is_dir():
                shutil.rmtree(target, ignore_errors=True)
            else:
                target.unlink()
        shutil.move(str(item), str(target))
    try:
        shutil.rmtree(old_dir, ignore_errors=True)
    except Exception:
        pass


def log(message):
    try:
        with open(LOG_PATH, "a", encoding="utf-8") as f:
            f.write(f"{message}\n")
    except Exception:  # pragma: no cover - best effort
        pass
