"""History popup window: searchable list with thumbnails, quick-paste (1-9), pin."""

from PySide6.QtCore import Qt, QTimer, QEvent, QSize, Slot
from PySide6.QtGui import QPixmap
from PySide6.QtWidgets import (
    QDialog,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QListWidget,
    QListWidgetItem,
    QPushButton,
    QVBoxLayout,
)

import config
import database


KIND_ICON = {"text": "T", "files": "F", "image": "I"}


class HistoryWindow(QDialog):
    def __init__(self, db: database.Database, cfg: dict, on_paste):
        super().__init__(None, Qt.WindowStaysOnTopHint | Qt.FramelessWindowHint)
        self.db = db
        self.cfg = cfg
        self.on_paste = on_paste
        self._items = []
        self._thumb_pixmaps = {}  # item_id -> QPixmap

        self.setWindowTitle("CopyVault — History")
        self.resize(760, 520)
        self._apply_theme()

        layout = QVBoxLayout(self)
        layout.setContentsMargins(12, 12, 12, 12)
        layout.setSpacing(8)

        # Smart suggestions bar
        self.sugg_label = QLabel("Smart suggestions")
        self.sugg_label.setStyleSheet("color: #888; font-size: 12px; font-weight: bold;")
        self.sugg_label.hide()
        layout.addWidget(self.sugg_label)

        self.sugg_chips = QHBoxLayout()
        layout.addLayout(self.sugg_chips)

        # Search
        self.search = QLineEdit()
        self.search.setPlaceholderText("Search clipboard history…")
        self.search.textChanged.connect(self._on_search)
        layout.addWidget(self.search)

        # List
        self.list = QListWidget()
        self.list.setAlternatingRowColors(True)
        self.list.setIconSize(QSize(48, 48))
        self.list.currentRowChanged.connect(self._on_row_changed)
        self.list.itemDoubleClicked.connect(self._on_double_click)
        layout.addWidget(self.list, stretch=1)

        # Footer: pin + count + hint
        footer = QHBoxLayout()
        self.pin_btn = QPushButton("Pin / Unpin")
        self.pin_btn.setCheckable(True)
        self.pin_btn.clicked.connect(self._toggle_pin)
        self.del_btn = QPushButton("Delete (Del)")
        self.del_btn.clicked.connect(self._delete_selected)
        self.count_lbl = QLabel("0 items")
        self.count_lbl.setStyleSheet("color: #888; font-size: 11px;")
        self.hint_lbl = QLabel("1–9: quick paste · Enter: paste · Esc: close")
        self.hint_lbl.setStyleSheet("color: #888; font-size: 11px;")
        footer.addWidget(self.pin_btn)
        footer.addWidget(self.del_btn)
        footer.addStretch()
        footer.addWidget(self.count_lbl)
        footer.addWidget(self.hint_lbl)
        layout.addLayout(footer)

        self.list.installEventFilter(self)
        self.refresh()

    # ------------------------------------------------------------------ UI

    def _apply_theme(self):
        dark = config.resolve_theme(self.cfg.get("theme", "windows")) == "dark"
        accent = config.get_windows_accent()
        if dark:
            self.setStyleSheet(
                f"""
                QDialog {{ background: #1e1e2e; color: #cdd6f4; }}
                QLineEdit {{ background: #313244; color: #cdd6f4; border: 1px solid #45475a;
                           border-radius: 6px; padding: 6px; font-size: 13px; }}
                QListWidget {{ background: #1e1e2e; color: #cdd6f4; border: 1px solid #45475a;
                              border-radius: 6px; outline: none; }}
                QListWidget::item {{ padding: 10px; border-bottom: 1px solid #313244; }}
                QListWidget::item:selected {{ background: #45475a; color: #f5e0dc; }}
                QPushButton {{ background: #45475a; color: #cdd6f4; border: 1px solid #6c7086;
                              border-radius: 6px; padding: 5px 14px; }}
                QPushButton:checked {{ background: {accent}; color: #1e1e2e; font-weight: bold; }}
                QLabel {{ color: #a6adc8; }}
                QFrame {{ background: #313244; border-radius: 8px; }}
                """
            )
        else:
            self.setStyleSheet(
                """
                QDialog { background: #f5f5f7; color: #1d1d1f; }
                QLineEdit { background: #ffffff; color: #1d1d1f; border: 1px solid #d1d1d6;
                           border-radius: 6px; padding: 6px; font-size: 13px; }
                QListWidget { background: #ffffff; color: #1d1d1f; border: 1px solid #d1d1d6;
                              border-radius: 6px; outline: none; }
                QListWidget::item { padding: 10px; border-bottom: 1px solid #efefef; }
                QListWidget::item:selected { background: #0a84ff; color: #ffffff; }
                QPushButton { background: #e5e5ea; color: #1d1d1f; border: 1px solid #d1d1d6;
                              border-radius: 6px; padding: 5px 14px; }
                QPushButton:checked { background: #0a84ff; color: #ffffff; font-weight: bold; }
                QLabel { color: #6e6e73; }
                QFrame { background: #f0f0f0; border-radius: 8px; }
                """
            )

    @Slot()
    def refresh(self):
        search = self.search.text().strip()
        self._items = self.db.get_items(search=search, limit=200, include_redacted=True)
        self._rebuild_list()
        self._update_suggestions()

    def _rebuild_list(self):
        self.list.clear()
        self._thumb_pixmaps.clear()
        for idx, item in enumerate(self._items):
            kind = item.get("kind", "text")
            icon = self._make_icon(kind, item.get("thumbnail_path"), idx)
            tags = item.get("tags") or ""
            tag_chip = f" [{tags}]" if tags else ""
            redacted = " 🔒" if item.get("redacted") else ""
            pinned = "📌 " if item.get("pinned") else ""
            preview = item.get("preview", "")
            # Show number shortcut for top 9
            shortcut = f"{idx + 1} " if idx < 9 else ""
            text = f"{shortcut}{pinned}{KIND_ICON.get(kind, '•')} {preview}{tag_chip}{redacted}"
            item_widget = QListWidgetItem(icon, text)
            item_widget.setData(Qt.UserRole, item["id"])
            self.list.addItem(item_widget)
        self.count_lbl.setText(f"{len(self._items)} items")
        if self._items:
            self.list.setCurrentRow(0)

    def _make_icon(self, kind, thumbnail_path, idx):
        """Return a QIcon: thumbnail pixmap for images, otherwise a text chip."""
        from PySide6.QtGui import QIcon, QPainter, QColor, QFont, QPen
        from PySide6.QtCore import QRect, Qt as QtCore

        if kind == "image" and thumbnail_path:
            pix = QPixmap(thumbnail_path)
            if not pix.isNull():
                pix = pix.scaled(48, 48, QtCore.KeepAspectRatioByExpanding, QtCore.SmoothTransformation)
                # Crop to square
                sz = min(pix.width(), pix.height())
                x = (pix.width() - sz) // 2
                y = (pix.height() - sz) // 2
                pix = pix.copy(x, y, sz, sz)
                self._thumb_pixmaps[idx] = pix
                return QIcon(pix)

        # Fallback: draw a kind chip
        pix = QPixmap(48, 48)
        dark = config.resolve_theme(self.cfg.get("theme", "windows")) == "dark"
        pix.fill(QColor("#45475a" if dark else "#d1d1d6"))
        painter = QPainter(pix)
        painter.setRenderHint(QPainter.Antialiasing)
        kind_color = {"text": "#46e6ff", "files": "#ffd98a", "image": "#51ff7a"}.get(kind, "#cdd6f4")
        painter.setPen(QPen(QColor(kind_color)))
        painter.setBrush(QColor(kind_color))
        painter.drawRoundedRect(6, 6, 36, 36, 8, 8)
        painter.setPen(QColor("#1e1e2e"))
        painter.setFont(QFont("Segoe UI", 16, QFont.Bold))
        painter.drawText(QRect(0, 0, 48, 48), QtCore.AlignCenter, KIND_ICON.get(kind, "•"))
        painter.end()
        return QIcon(pix)

    def _on_search(self):
        self.refresh()

    def _on_row_changed(self, idx):
        self.pin_btn.setChecked(False)
        if 0 <= idx < len(self._items):
            self.pin_btn.setChecked(bool(self._items[idx].get("pinned")))

    def _on_double_click(self, item):
        self._paste_selected()

    def _toggle_pin(self):
        idx = self.list.currentRow()
        if 0 <= idx < len(self._items):
            item = self._items[idx]
            new_val = not bool(item.get("pinned"))
            self.db.set_pinned(item["id"], new_val)
            item["pinned"] = new_val
            self.pin_btn.setChecked(new_val)
            self.refresh()

    def _delete_selected(self):
        idx = self.list.currentRow()
        if 0 <= idx < len(self._items):
            item_id = self._items[idx]["id"]
            self.db.delete_item(item_id)
            self.refresh()

    def _paste_selected(self):
        idx = self.list.currentRow()
        if 0 <= idx < len(self._items):
            item_id = self._items[idx]["id"]
            self.accept()
            QTimer.singleShot(80, lambda: self.on_paste(item_id))

    # ------------------------------------------------------------------ suggestions

    def _update_suggestions(self):
        while self.sugg_chips.count():
            child = self.sugg_chips.takeAt(0)
            if child.widget():
                child.widget().deleteLater()

        if not self.cfg.get("smart_suggestions", True):
            self.sugg_label.hide()
            return

        source_app = self._items[0].get("source_app", "") if self._items else ""
        app_lower = source_app.lower()
        if any(k in app_lower for k in ("code", "visual studio", "pycharm", "sublime", "notepad++")):
            wanted = ["Code", "URL", "Plain Text"]
        elif any(k in app_lower for k in ("chrome", "edge", "firefox", "opera", "brave")):
            wanted = ["URL", "Email", "Plain Text"]
        else:
            wanted = ["Plain Text", "URL", "Email"]

        shown = 0
        for item in self._items:
            tags = [t.strip() for t in (item.get("tags") or "").split(",") if t.strip()]
            if any(t in wanted for t in tags) and shown < 3:
                self._add_chip(item)
                shown += 1

        self.sugg_label.setVisible(bool(shown))

    def _add_chip(self, item):
        btn = QPushButton(item.get("preview", "")[:40])
        btn.setCursor(Qt.PointingHandCursor)
        btn.setStyleSheet(
            "QPushButton { text-align: left; padding: 4px 8px; border: 1px solid #45475a; "
            "border-radius: 4px; background: transparent; }"
            "QPushButton:hover { background: #313244; }"
        )
        btn.clicked.connect(lambda _=False, iid=item["id"]: self._paste_chip(iid))
        self.sugg_chips.addWidget(btn)

    def _paste_chip(self, item_id):
        self.accept()
        QTimer.singleShot(80, lambda: self.on_paste(item_id))

    # ------------------------------------------------------------------ keys (1-9 quick paste, Enter, Esc, Del)

    def eventFilter(self, obj, event):
        if obj is self.list and event.type() == QEvent.KeyPress:
            key = event.key()
            if key in (Qt.Key_Return, Qt.Key_Enter):
                self._paste_selected()
                return True
            if key == Qt.Key_Escape:
                self.reject()
                return True
            if key == Qt.Key_Delete:
                self._delete_selected()
                return True
            # Number keys 1-9: quick paste
            if Qt.Key_1 <= key <= Qt.Key_9:
                idx = key - Qt.Key_1
                if idx < len(self._items):
                    item_id = self._items[idx]["id"]
                    self.accept()
                    QTimer.singleShot(80, lambda: self.on_paste(item_id))
                    return True
        return super().eventFilter(obj, event)

    def closeEvent(self, event):
        self.hide()
        event.ignore()
