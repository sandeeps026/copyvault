"""PII / secret detection and masking for clipboard items."""

import re

SECRET_PATTERNS = [
    re.compile(r"sk_live_[A-Za-z0-9]{24,}"),
    re.compile(r"sk_test_[A-Za-z0-9]{24,}"),
    re.compile(r"sk-[A-Za-z0-9]{20,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"(?i)\b(password|passwd|pwd|secret|token|api[_-]?key)\s*[:=]\s*\S+"),
]

EMAIL_RE = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
PHONE_RE = re.compile(r"\b\d{3}[-. ]?\d{3}[-. ]?\d{4}\b")
SSN_RE = re.compile(r"\b\d{3}-\d{2}-\d{4}\b")
CC_RE = re.compile(r"\b\d{4}[- ]?\d{4}[- ]?\d{4}[- ]?\d{4}\b")


def scan(text):
    """Return (is_secret, reasons, redacted_text)."""
    if not text:
        return False, [], ""

    reasons = []
    redacted = text

    for pat in SECRET_PATTERNS:
        if pat.search(text):
            reasons.append("secret")
            redacted = pat.sub("[REDACTED]", redacted)

    if EMAIL_RE.search(text):
        reasons.append("email")

    if SSN_RE.search(text):
        reasons.append("ssn")
        redacted = SSN_RE.sub("[REDACTED]", redacted)

    if CC_RE.search(text):
        reasons.append("credit_card")
        redacted = CC_RE.sub("[REDACTED]", redacted)

    return (len(reasons) > 0, reasons, redacted)


def is_secret_text(text):
    is_secret, _, _ = scan(text)
    return is_secret
