#!/usr/bin/env python3
"""Deterministically validate a documentation-only dogfood change set."""

from __future__ import annotations

import json
import re
import sys

SECRET_PATTERNS = [
    re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----"),
    re.compile(r"\bgh[pousr]_[A-Za-z0-9_]{20,}\b"),
    re.compile(r"\bsk-[A-Za-z0-9_-]{20,}\b"),
]


def fail(detail: str) -> int:
    print(json.dumps({
        "status": "failed",
        "checks": [{"name": "documentation-change", "status": "failed", "detail": detail}],
    }))
    return 1


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except (json.JSONDecodeError, UnicodeDecodeError):
        return fail("stdin must contain one JSON node-input object")

    change = payload.get("change") if isinstance(payload, dict) else None
    files = change.get("files") if isinstance(change, dict) else None
    if not isinstance(files, list) or not files:
        return fail("change set must contain files")
    for item in files:
        if not isinstance(item, dict):
            return fail("every file change must be an object")
        path = item.get("path")
        content = item.get("content")
        if (
            not isinstance(path, str)
            or not path.startswith("docs/")
            or path.startswith("docs/.")
            or ".." in path.split("/")
            or not path.endswith(".md")
        ):
            return fail("dogfood changes are restricted to safe docs/*.md paths")
        if item.get("changeType") not in {"added", "modified"}:
            return fail("only added or modified documentation files are supported")
        if not isinstance(content, str) or not content.strip():
            return fail("documentation content must be non-empty")
        if any(pattern.search(content) for pattern in SECRET_PATTERNS):
            return fail("documentation contains secret-shaped content")

    print(json.dumps({
        "status": "passed",
        "checks": [{"name": "documentation-change", "status": "passed"}],
    }))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
