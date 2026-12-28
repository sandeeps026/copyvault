"""AI tagging: Ollama client with a rule-based fallback."""

import json
import os
import re
import urllib.error
import urllib.request

import config

TAGS = [
    "Code",
    "Password/Secret",
    "URL",
    "Email",
    "File Path",
    "Plain Text",
    "Image",
]

EMAIL_RE = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
URL_RE = re.compile(r"^https?://", re.IGNORECASE)
CODE_HINTS = (
    "def ", "class ", "import ", "from ", "function ", "const ", "let ", "var ",
    "#include", "SELECT ", "INSERT ", "UPDATE ", "DELETE ", "{", "}", "=>",
    "->", "public ", "private ", "async ", "await ",
)
FILE_HINTS = ("C:\\", "\\\\", ".exe", ".dll", ".ps1", ".bat", ".sh", ".py", ".txt", ".json", ".csv")


def rule_based_tag(kind, content, preview=""):
    text = (content or preview or "").strip()

    if kind == "image":
        return "Image"
    if kind == "files":
        return "File Path"
    if not text:
        return "Plain Text"

    lower = text.lower()

    if any(sig in lower for sig in ("sk_live", "sk_test", "sk-", "begin private key", "api_key", "api-secret", "access_token")):
        return "Password/Secret"
    if re.search(r"(?i)\b(password|passwd|pwd|secret|token)\s*[:=]\s*\S+", text):
        return "Password/Secret"

    if EMAIL_RE.search(text) and len(text.splitlines()) <= 3:
        return "Email"

    if URL_RE.match(text):
        return "URL"

    if any(hint in text for hint in CODE_HINTS):
        return "Code"

    if any(hint in text for hint in FILE_HINTS) or os.path.exists(text):
        return "File Path"

    return "Plain Text"


def _ollama_tag(kind, content, preview, cfg):
    if not cfg.get("ollama_enabled"):
        return None
    url = cfg.get("ollama_url", "http://localhost:11434") + "/api/generate"
    model = cfg.get("ollama_model", "llama3.2")
    tag_list = ", ".join(TAGS)
    prompt = (
        f"Classify this clipboard item into exactly one of these tags: {tag_list}.\n"
        f"Item type: {kind}\n"
        f"Content preview: {preview[:300]}\n"
        "Reply with only the tag name, nothing else."
    )
    payload = {"model": model, "prompt": prompt, "stream": False}
    data = json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=data, headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            result = json.loads(resp.read().decode("utf-8"))
        tag = (result.get("response") or "").strip()
        for t in TAGS:
            if t.lower() in tag.lower():
                return t
        return None
    except (urllib.error.URLError, urllib.error.HTTPError, OSError, ValueError, Exception):
        return None


def tag_item(kind, content, preview=""):
    cfg = config.load_config()
    tag = _ollama_tag(kind, content, preview, cfg)
    if tag:
        config.log(f"[AI] Ollama tag: {tag} | kind={kind} | preview={preview[:60]!r}")
        return tag
    tag = rule_based_tag(kind, content, preview)
    config.log(f"[AI] Rule tag: {tag} | kind={kind} | preview={preview[:60]!r}")
    return tag
