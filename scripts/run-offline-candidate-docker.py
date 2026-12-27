#!/usr/bin/env python3
"""Consume one operator-private offline scheduler request (Docker only)."""

import argparse
import json
import os
from pathlib import Path
import re
import runpy
import stat
import sys
import tempfile
from uuid import UUID

A = runpy.run_path(str(Path(__file__).with_name("preflight-candidate-docker.py")))
Denied, require, canonical = A["Denied"], A["require"], A["canonical"]
LIMIT = 8192
MIXED = runpy.run_path(str(Path(__file__).with_name("preflight-mixed-candidate.py")))


def unique(pairs):
    result = {}
    for key, value in pairs:
        require(key not in result, "duplicate JSON field")
        result[key] = value
    return result


def private_slot(root):
    st = root.lstat()
    require(root == root.resolve(strict=True) and stat.S_ISDIR(st.st_mode)
            and st.st_uid == os.getuid() and st.st_mode & 0o077 == 0, "unsafe handoff slot")


def read(root, name):
    fd = os.open(root / name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        st = os.fstat(file.fileno())
        require(stat.S_ISREG(st.st_mode) and st.st_uid == os.getuid() and st.st_nlink == 1
                and st.st_mode & 0o077 == 0 and 0 < st.st_size <= LIMIT, "unsafe handoff file")
        raw = file.read(LIMIT + 1)
    require(len(raw) == st.st_size, "handoff file changed")
    return json.loads(raw, object_pairs_hook=unique)


def install(root, name, value):
    install_bytes(root, name, canonical(value), LIMIT)


def install_bytes(root, name, body, limit):
    require(0 < len(body) <= limit, "invalid handoff record size")
    with tempfile.NamedTemporaryFile(dir=root) as file:
        file.write(body)
        file.flush()
        os.fsync(file.fileno())
        # Never replace a claim or terminal record, even after a restart.
        os.link(file.name, root / name, follow_symlinks=False)
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def dispatch(args, execute=A["execute"]):
    root = args.slot
    private_slot(root)
    request = read(root, "request.json")
    name = request["profile"]["name"]
    mixed = name == "rust-sql-v1"
    require(isinstance(request, dict) and
            set(request) == {"version", "grantId", "blueprintSha256", "testNode",
                             "candidate", "receiptSha256", "profile"}
                | ({"mixedCommit"} if mixed else {"frontendTree"})
            and type(request["version"]) is int and request["version"] == 1,
            "unsupported handoff request")
    grant = UUID(request["grantId"])
    require(grant.int != 0 and str(grant) == request["grantId"]
            and re.fullmatch(r"[a-f0-9]{64}", request["blueprintSha256"])
            and re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", request["testNode"])
            and re.fullmatch(r"[a-f0-9]{64}", request["receiptSha256"])
            and re.fullmatch(r"[a-f0-9]{40}", request["mixedCommit" if mixed else "frontendTree"]), "invalid handoff identity")
    if mixed:
        profile = MIXED["profile"]()
    else:
        require(args.node_distribution is not None and args.cache_seed is not None,
                "frontend validator inputs missing")
        policy, script = A["P"]["policy"](), A["P"]["probe_script"](True)
        profile = A["profile"](name, policy, script)
    require(canonical(profile) == canonical(request["profile"]), "adapter profile pin mismatch")
    binding = canonical(request)

    def authorize():
        private_slot(root)
        require(all(canonical(read(root, file)) == binding for file in ("grant.json", "request.json")),
                "handoff authorization changed")

    authorize()
    screenshot = A["P"]["SCREENSHOT_NAME"]
    require(not any(os.path.lexists(root / f) for f in ("result.json", "receipt.json", screenshot)),
            "attempt already resolved")
    receipt = A["read_receipt"](args.receipt, request["receiptSha256"])
    require(canonical(receipt) == canonical(request["candidate"]), "wrong staging receipt")
    install(root, "claimed.json", request)
    args.profile, args.profile_sha256 = name, profile["policySha256"]
    args.receipt_sha256 = request["receiptSha256"]
    expected = {key: request[key] for key in ("candidate", "receiptSha256", "frontendTree", "profile")
                if key in request}
    def capture(png):
        authorize()
        install_bytes(root, screenshot, png, A["P"]["SCREENSHOT_LIMIT"])

    try:
        authorize()
        if mixed:
            evidence = MIXED["execute"](args, request, authorize, require)
        else:
            evidence = execute(args, authorize, expected,
                               **({"capture": capture} if name == "browser-evidence" else {}))
    except Exception:
        # Never copy adapter/candidate diagnostics into the handoff. Revocation or
        # lost durability leaves the claim unresolved and can never yield a pass.
        authorize()
        install(root, "result.json", {"status": "failed", "request": request})
        raise
    authorize()
    install(root, "result.json", {"status": "passed", "request": request, "evidence": evidence})


def write_readiness(args):
    require(args.readiness is not None and args.trusted_checkout is not None
            and args.run_id is not None and args.grant_id is not None,
            "incomplete readiness request")
    run_id, grant_id = UUID(args.run_id), UUID(args.grant_id)
    require(run_id.int != 0 and grant_id.int != 0, "invalid readiness identity")
    parent = args.readiness.parent
    private_slot(parent)
    require(args.readiness.is_absolute() and args.readiness.parent == parent
            and not os.path.lexists(args.readiness), "unsafe readiness path")
    # This performs the real pinned image, toolchain, registry, driver and
    # trusted-checkout inspection before any provider call is admissible.
    MIXED["preflight"](args.trusted_checkout, require)
    install(parent, args.readiness.name, {
        "version": 1, "runId": str(run_id), "grantId": str(grant_id),
        "assetsSha256": MIXED["assets_sha256"](),
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for name in ("slot", "receipt", "node-distribution", "cache-seed", "trusted-checkout", "readiness"):
        parser.add_argument("--" + name, type=Path)
    parser.add_argument("--run-id")
    parser.add_argument("--grant-id")
    try:
        args = parser.parse_args()
        if args.readiness is not None:
            write_readiness(args)
        else:
            require(args.slot is not None and args.receipt is not None, "missing handoff inputs")
            dispatch(args)
    except Exception:
        print("offline Docker handoff denied or failed; inspect private attempt and cleanup", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
