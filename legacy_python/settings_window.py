"""Settings dialog: GUI for all CopyVault options (no JSON editing required)."""

from PySide6.QtCore import Qt
from PySide6.QtWidgets import (
    QCheckBox,
    QColorDialog,
    QDialog,
    QDialogButtonBox,
    QFormLayout,
    QGroupBox,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QMessageBox,
    QPushButton,
    QSpinBox,
    QVBoxLayout,
)

import config


class SettingsWindow(QDialog):
    def __init__(self, cfg: dict, parent=None):
        super().__init__(parent)
        self.setWindowTitle("CopyVault — Settings")
        self.setMinimumWidth(560)
        self.cfg = dict(cfg)
        self._ui = {}
        self._build_ui()
        self._load_into_ui()

    # ------------------------------------------------------------------ build

    def _build_ui(self):
        layout = QVBoxLayout(self)
        layout.setSpacing(16)

        # --- General ---
        gen = QGroupBox("General")
        form = QFormLayout(gen)

        self._ui["startup"] = QCheckBox("Run CopyVault when Windows starts")
        self._ui["startup"].setChecked(config.is_startup_enabled())
        form.addRow(self._ui["startup"])

        self._ui["hotkey"] = QLineEdit(self.cfg.get("hotkey", "win+v"))
        self._ui["hotkey"].setPlaceholderText("e.g. win+v")
        self._ui["hotkey"].setToolTip("Global hotkey to open the history popup")
        form.addRow("Open history hotkey:", self._ui["hotkey"])

        self._ui["max_history"] = QSpinBox()
        self._ui["max_history"].setRange(50, 5000)
        self._ui["max_history"].setValue(self.cfg.get("max_history", 500))
        form.addRow("Max history items:", self._ui["max_history"])

        self._ui["theme"] = QLineEdit(self.cfg.get("theme", "windows"))
        self._ui["theme"].setPlaceholderText("windows / light / dark")
        form.addRow("Theme:", self._ui["theme"])

        self._ui["redaction"] = QCheckBox("Mask secrets (API keys, emails, etc.) before paste")
        self._ui["redaction"].setChecked(self.cfg.get("redaction_enabled", True))
        form.addRow(self._ui["redaction"])

        self._ui["smart_suggestions"] = QCheckBox("Show smart paste suggestions based on active app")
        self._ui["smart_suggestions"].setChecked(self.cfg.get("smart_suggestions", True))
        form.addRow(self._ui["smart_suggestions"])

        layout.addWidget(gen)

        # --- Security ---
        sec = QGroupBox("Security & Privacy")
        secform = QFormLayout(sec)

        self._ui["encrypt_storage"] = QCheckBox("Encrypt stored clipboard items (DPAPI — Windows user only)")
        self._ui["encrypt_storage"].setChecked(self.cfg.get("encrypt_storage", False))
        self._ui["encrypt_storage"].setToolTip(
            "Stored clipboard text is encrypted so only this Windows user can read it. "
            "Enabling/disabling does not re-encrypt existing items."
        )
        secform.addRow(self._ui["encrypt_storage"])

        layout.addWidget(sec)

        # --- AI / Ollama ---
        ai = QGroupBox("AI tagging (optional, local Ollama)")
        aiform = QFormLayout(ai)

        self._ui["ollama_enabled"] = QCheckBox("Use Ollama for tagging (rule-based fallback if off)")
        self._ui["ollama_enabled"].setChecked(self.cfg.get("ollama_enabled", False))
        aiform.addRow(self._ui["ollama_enabled"])

        self._ui["ollama_url"] = QLineEdit(self.cfg.get("ollama_url", "http://localhost:11434"))
        self._ui["ollama_url"].setPlaceholderText("http://localhost:11434")
        aiform.addRow("Ollama URL:", self._ui["ollama_url"])

        self._ui["ollama_model"] = QLineEdit(self.cfg.get("ollama_model", "llama3.2"))
        self._ui["ollama_model"].setPlaceholderText("llama3.2")
        aiform.addRow("Ollama model:", self._ui["ollama_model"])

        layout.addWidget(ai)

        # --- Buttons ---
        buttons = QDialogButtonBox(QDialogButtonBox.Save | QDialogButtonBox.Cancel)
        buttons.accepted.connect(self._on_save)
        buttons.rejected.connect(self.reject)
        layout.addWidget(buttons)

    # ------------------------------------------------------------------ load / save

    def _load_into_ui(self):
        pass  # values already set in _build_ui from cfg

    def _collect(self):
        self.cfg["startup"] = bool(self._ui["startup"].isChecked())
        self.cfg["hotkey"] = self._ui["hotkey"].text().strip() or "win+v"
        self.cfg["max_history"] = int(self._ui["max_history"].value())
        self.cfg["theme"] = self._ui["theme"].text().strip() or "windows"
        self.cfg["redaction_enabled"] = bool(self._ui["redaction"].isChecked())
        self.cfg["smart_suggestions"] = bool(self._ui["smart_suggestions"].isChecked())
        self.cfg["encrypt_storage"] = bool(self._ui["encrypt_storage"].isChecked())
        self.cfg["ollama_enabled"] = bool(self._ui["ollama_enabled"].isChecked())
        self.cfg["ollama_url"] = self._ui["ollama_url"].text().strip() or "http://localhost:11434"
        self.cfg["ollama_model"] = self._ui["ollama_model"].text().strip() or "llama3.2"
        self.cfg["first_run"] = False
        return self.cfg

    def _on_save(self):
        self._collect()
        try:
            config.save_config(self.cfg)
            config.set_startup(self.cfg["startup"])
        except Exception as e:  # pragma: no cover
            QMessageBox.warning(self, "Save failed", f"Could not save settings:\n{e}")
            return
        self.accept()
