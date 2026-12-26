#!/usr/bin/env python3
"""Build an exact-head Discord human-approval node configuration."""

from __future__ import annotations

import hashlib
import json
import re
import sys
from typing import Any

CONNECTION = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
REPOSITORY = re.compile(r"^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$")
SNOWFLAKE = re.compile(r"^[0-9]{1,20}$")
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
    scope = payload.get("approvalScope")
    pull_request = payload.get("pullRequest")
    if not isinstance(repository, str) or REPOSITORY.fullmatch(repository) is None:
        return invalid("repository is invalid")
    if not isinstance(scope, dict) or scope.get("status") != "configured":
        return invalid("Discord approval scope is not configured")
    if not isinstance(pull_request, dict):
        return invalid("pull request output is invalid")

    connection = scope.get("connection")
    guild_id = scope.get("guildId")
    channel_id = scope.get("channelId")
    thread_id = scope.get("threadId")
    number = pull_request.get("number")
    head_sha = pull_request.get("headSha")
    if not isinstance(connection, str) or CONNECTION.fullmatch(connection) is None:
        return invalid("Discord connection is invalid")
    if not isinstance(guild_id, str) or SNOWFLAKE.fullmatch(guild_id) is None:
        return invalid("Discord guild is invalid")
    if not isinstance(channel_id, str) or SNOWFLAKE.fullmatch(channel_id) is None:
        return invalid("Discord channel is invalid")
    if thread_id is not None and (
        not isinstance(thread_id, str) or SNOWFLAKE.fullmatch(thread_id) is None
    ):
        return invalid("Discord thread is invalid")
    if not isinstance(number, int) or isinstance(number, bool) or number < 1:
        return invalid("pull request number is invalid")
    if not isinstance(head_sha, str) or SHA.fullmatch(head_sha) is None:
        return invalid("pull request head is invalid")

    action = {
        "action": "github.merge",
        "expectedHeadSha": head_sha,
        "pullRequestNumber": number,
        "repository": repository,
    }
    action_sha256 = hashlib.sha256(
        json.dumps(action, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    discord = {
        "connection": connection,
        "guildId": guild_id,
        "channelId": channel_id,
    }
    if thread_id is not None:
        discord["threadId"] = thread_id

    print(
        json.dumps(
            {
                "contractVersion": "autofactum.dev/v1alpha1",
                "policyVersion": "autofactum.discord-pr-approval/v1",
                "adapters": ["discord"],
                "requiredApprovals": 1,
                "repository": repository,
                "pullRequestNumber": number,
                "expectedHeadSha": head_sha,
                "actionSha256": action_sha256,
                "discord": discord,
            },
            sort_keys=True,
            separators=(",", ":"),
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
