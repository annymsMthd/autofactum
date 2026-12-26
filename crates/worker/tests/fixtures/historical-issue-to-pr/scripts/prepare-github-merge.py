#!/usr/bin/env python3
"""Build an exact-head GitHub merge node configuration."""

from __future__ import annotations

import json
import re
import sys
from typing import Any

REPOSITORY = re.compile(r"^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$")
SHA = re.compile(r"^[0-9a-f]{40}$")


def invalid(message: str) -> int:
    print(message, file=sys.stderr)
    return 1


def main() -> int:
    try:
        payload: Any = json.load(sys.stdin)
    except (json.JSONDecodeError, UnicodeDecodeError):
        return invalid("stdin must contain one JSON node-input object")
    if not isinstance(payload, dict):
        return invalid("node input must be an object")

    repository = payload.get("repository")
    pull_request = payload.get("pullRequest")
    if not isinstance(repository, str) or REPOSITORY.fullmatch(repository) is None:
        return invalid("repository is invalid")
    if not isinstance(pull_request, dict):
        return invalid("pull request output is invalid")
    number = pull_request.get("number")
    head_sha = pull_request.get("headSha")
    if not isinstance(number, int) or isinstance(number, bool) or number < 1:
        return invalid("pull request number is invalid")
    if not isinstance(head_sha, str) or SHA.fullmatch(head_sha) is None:
        return invalid("pull request head is invalid")

    print(
        json.dumps(
            {
                "contractVersion": "autofactum.dev/v1alpha1",
                "repository": repository,
                "pullRequestNumber": number,
                "expectedHeadSha": head_sha,
                "approvalNodeId": "discord-approval",
                "requiredChecks": ["deployment", "frontend", "rust"],
                "requireStatusChecks": True,
                "allowDraft": False,
            },
            sort_keys=True,
            separators=(",", ":"),
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
