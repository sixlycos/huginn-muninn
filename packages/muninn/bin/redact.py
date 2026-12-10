#!/usr/bin/env python3
"""
Muninn 3-Stage Redaction Engine (redact.py).
Stage 1: Sensitive key=value / JSON key: value assignments
Stage 2: PEM private key blocks & live API/cloud/JWT/webhook token prefixes
Stage 3: URL userinfo credentials & sensitive query parameters
"""
from __future__ import annotations

import re
import urllib.parse

# Stage 1: Sensitive key assignment patterns
_KEY_ASSIGN_RE = re.compile(
    r"(?i)"
    r"(\b(?:api[_-]?key|secret[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|"
    r"private[_-]?key|client[_-]?secret|webhook[_-]?secret|signing[_-]?secret|"
    r"database[_-]?url|db[_-]?password|password|passwd|bearer|x-api-key|authorization)"
    r"\s*(?:=|:)\s*[\"']?)"
    r"([A-Za-z0-9_\-\.\+/=:@]{8,})"
    r"([\"']?)"
)

_BEARER_RE = re.compile(r"(?i)(\bBearer\s+)([A-Za-z0-9_\-\.\+/=]{12,})")

# Stage 2: PEM blocks & known token prefixes
_PEM_RE = re.compile(
    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----"
)

_TOKEN_PREFIX_RE = re.compile(
    r"(?:"
    r"sk_live_[A-Za-z0-9]{12,}|"
    r"sk_test_[A-Za-z0-9]{12,}|"
    r"rk_live_[A-Za-z0-9]{12,}|"
    r"(?!pk_live_)[a-z]{2,16}_live_[A-Za-z0-9]{16,}|"
    r"whsec_[A-Za-z0-9]{16,}|"
    r"re_[A-Za-z0-9]{20,}|"
    r"sk-proj-[A-Za-z0-9_\-]{16,}|"
    r"sk-ant-[A-Za-z0-9_\-]{16,}|"
    r"sk-[A-Za-z0-9_\-]{20,}|"
    r"xai-[A-Za-z0-9_\-]{20,}|"
    r"ghp_[A-Za-z0-9]{20,}|"
    r"gho_[A-Za-z0-9]{20,}|"
    r"github_pat_[A-Za-z0-9_]{24,}|"
    r"AKIA[0-9A-Z]{16}|"
    r"AIza[0-9A-Za-z_\-]{25,}|"
    r"sbp_[A-Za-z0-9]{24,}|"
    r"eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}"
    r")"
)

# Stage 3: URLs with userinfo or sensitive query parameters
_URL_RE = re.compile(r"https?://[^\s\"'<>)\]]+")
_SENSITIVE_QUERY_KEYS = {
    "token",
    "key",
    "api_key",
    "apikey",
    "sig",
    "signature",
    "secret",
    "access_token",
    "refresh_token",
    "auth",
    "password",
    "passwd",
    "code",
    "session",
}

_SAFE_PLACEHOLDERS = {
    "[redacted]",
    "redacted",
    "your-api-key",
    "your_api_key",
    "placeholder",
    "changeme",
    "example",
    "dummy",
    "xxxxxxxx",
}


def _scrub_url(match: re.Match[str]) -> str:
    raw = match.group(0)
    try:
        parts = urllib.parse.urlsplit(raw)
        netloc = parts.netloc
        changed = False
        if "@" in netloc:
            _, host = netloc.rsplit("@", 1)
            netloc = f"[REDACTED]@{host}"
            changed = True
        query = parts.query
        if query:
            pairs = urllib.parse.parse_qsl(query, keep_blank_values=True)
            new_pairs: list[tuple[str, str]] = []
            for k, v in pairs:
                if k.lower() in _SENSITIVE_QUERY_KEYS and v and v.lower() not in _SAFE_PLACEHOLDERS:
                    new_pairs.append((k, "[REDACTED]"))
                    changed = True
                else:
                    new_pairs.append((k, v))
            if changed:
                query = urllib.parse.urlencode(new_pairs)
        if not changed:
            return raw
        return urllib.parse.urlunsplit((parts.scheme, netloc, parts.path, query, parts.fragment))
    except Exception:
        return raw


def scrub(text: str) -> str:
    """Scrub secrets from text through all 3 stages."""
    if not text:
        return text

    # Stage 2 PEM first (multiline)
    out = _PEM_RE.sub("[REDACTED_PRIVATE_KEY]", text)

    # Stage 3 URLs before key=val so URL structure stays intact
    out = _URL_RE.sub(_scrub_url, out)

    # Stage 2 token prefixes
    out = _TOKEN_PREFIX_RE.sub("[REDACTED_TOKEN]", out)

    # Stage 1 Bearer & key=value
    out = _BEARER_RE.sub(r"\1[REDACTED]", out)

    def _mask_assign(m: re.Match[str]) -> str:
        prefix, val, suffix = m.group(1), m.group(2), m.group(3)
        if val.lower() in _SAFE_PLACEHOLDERS or val.startswith("[REDACTED"):
            return m.group(0)
        return f"{prefix}[REDACTED]{suffix}"

    out = _KEY_ASSIGN_RE.sub(_mask_assign, out)
    return out


def has_live_secret(text: str) -> bool:
    """Fast check for live secret tokens or PEM private keys."""
    if not text:
        return False
    return bool(_PEM_RE.search(text) or _TOKEN_PREFIX_RE.search(text))
