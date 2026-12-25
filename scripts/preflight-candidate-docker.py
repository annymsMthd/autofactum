#!/usr/bin/env python3
"""Trusted local Docker adapter. No listener or Factory receipt."""
import argparse
import binascii
import json
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import sys
from uuid import UUID

P = runpy.run_path(str(Path(__file__).with_name("preflight-build.py")))
Denied, require = P["Denied"], P["require"]
BASE = "refs/autofactum/base"
CANDIDATE = "refs/autofactum/candidate"
# Pin package entry points as well as the suite's npm argv and dependency lock.
PACKAGE = "3928aaefcbee2394f2696edb3899311209970c47"


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode("ascii")


def sha(value):
    return P["digest"](canonical(value))


def profile(name, policy, script):
    require(name in ("build", "browser", "browser-evidence"), "unsupported local Docker profile")
    descriptor = {
        "backend": "docker-only-preflight-v1",
        "buildPolicySha256": P["POLICY_HASH"],
        "buildProbeSha256": P["digest"](script.encode()),
        "packageBlob": PACKAGE,
        "buildCommand": policy["command"],
    }
    if name != "build":
        browser, shell, driver = P["browser_probe"](name == "browser-evidence")
        descriptor["browser"] = {
            "policy": browser, "security": P["security_options"](browser),
            "probeSha256": P["digest"](shell.encode()),
            "driverSha256": P["digest"](driver.encode()),
            "artifactLimits": P["ARTIFACT_LIMITS"],
        }
    if name == "browser-evidence":
        descriptor["screenshot"] = {"name": P["SCREENSHOT_NAME"], "maxBytes": P["SCREENSHOT_LIMIT"],
                                    "mediaType": "image/png"}
    return {"name": name, "version": 1, "policySha256": sha(descriptor)}


def read_receipt(path, pin):
    require(path.name == "receipt.json" and path.parent.name == "published",
            "expected a published staging receipt")
    parent = path.parent.lstat()
    require(stat.S_ISDIR(parent.st_mode) and parent.st_uid == os.getuid()
            and parent.st_mode & 0o077 == 0, "unsafe published directory")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        st = os.fstat(file.fileno())
        require(stat.S_ISREG(st.st_mode) and st.st_uid == os.getuid() and st.st_nlink == 1
                and 0 < st.st_size <= 8192, "unsafe receipt file")
        raw = file.read(8193)
    require(len(raw) == st.st_size and P["digest"](raw) == pin, "receipt pin mismatch")
    receipt = json.loads(raw)
    require(isinstance(receipt, dict) and
            set(receipt) in ({"version", "identity", "tree_sha"},
                             {"version", "identity", "tree_sha", "evidence_sha256"})
            and type(receipt["version"]) is int and receipt["version"] == 1,
            "unsupported candidate receipt")
    identity = receipt["identity"]
    require(isinstance(identity, dict) and
            set(identity) == {"run_id", "repository", "node_id", "base_sha", "batch_sha256"}
            and str(UUID(identity["run_id"])) == identity["run_id"]
            and all(isinstance(identity[key], str) and 0 < len(identity[key]) <= 512
                    for key in ("repository", "node_id"))
            and all(re.fullmatch("[a-f0-9]{40}", oid)
                    for oid in (identity["base_sha"], receipt["tree_sha"]))
            and re.fullmatch("[a-f0-9]{64}", identity["batch_sha256"]),
            "invalid candidate lineage")
    if "evidence_sha256" in receipt:
        value = receipt["evidence_sha256"]
        require(isinstance(value, list) and len(value) == 32 and
                all(type(byte) is int and 0 <= byte <= 255 for byte in value),
                "invalid candidate evidence digest")
    return receipt


def candidate_source(git, receipt):
    base, tree = receipt["identity"]["base_sha"], receipt["tree_sha"]
    require(git("rev-parse", "--verify", BASE + "^{commit}").strip() == base.encode()
            and git("rev-parse", "--verify", CANDIDATE).strip() == tree.encode()
            and git("cat-file", "-t", tree).strip() == b"tree", "candidate ref drift")
    changed = git("diff-tree", "--no-commit-id", "--no-renames", "-r", "--name-only", "-z",
                  base, tree).split(b"\0")
    require(changed.pop() == b"" and changed and all(path.startswith(b"frontend/") for path in changed),
            "candidate must change only frontend files")
    subtree = git("rev-parse", "--verify", tree + ":frontend").strip().decode("ascii")
    require(re.fullmatch("[a-f0-9]{40}", subtree) and git("cat-file", "-t", subtree).strip() == b"tree",
            "invalid frontend tree")
    require(git("ls-tree", subtree, "--", "package.json").strip() ==
            f"100644 blob {PACKAGE}\tpackage.json".encode(), "package command drift")
    return subtree


def verify_tool(tool, policy):
    # GNU tar silently skips sockets: the archive pin alone does not rule
    # out a socket inode in the bind. Walk without following symlinks first.
    def unreadable(_error):
        raise Denied("unreadable tool fixture")

    for directory, dirs, files in os.walk(tool, followlinks=False, onerror=unreadable):
        for name in (*dirs, *files):
            path = Path(directory) / name
            mode = path.lstat().st_mode
            if stat.S_ISLNK(mode):
                require(not os.path.isabs(os.readlink(path))
                        and path.resolve(strict=True).is_relative_to(tool), "unsafe tool link")
            else:
                require(stat.S_ISDIR(mode) or stat.S_ISREG(mode), "unsafe tool entry")
    require(P["archive_digest"](tool) == policy["node_distribution_tar_sha256"], "Node distribution drift")


def execute(args, authorize=lambda: None, expected=None, *, capture=None):
    policy, script = P["policy"](), P["probe_script"](True)
    selected = profile(args.profile, policy, script)
    require(selected["policySha256"] == args.profile_sha256, "profile pin mismatch")
    receipt = read_receipt(args.receipt, args.receipt_sha256)
    git_dir = args.receipt.parent / "git"
    require(git_dir.is_dir() and not git_dir.is_symlink(), "missing staged Git store")

    def git(*argv):
        return P["git_command"]("--git-dir", str(git_dir), *argv)

    subtree = candidate_source(git, receipt)
    git("fsck", "--full", "--no-reflogs", "--no-dangling")
    tool = P["pinned_tool"](args.node_distribution, policy)
    binding = {"candidate": receipt, "receiptSha256": args.receipt_sha256,
               "frontendTree": subtree, "profile": selected}
    if expected is not None:
        require(all(binding[key] == expected[key] for key in binding), "candidate binding mismatch")
    browser = args.profile != "build"
    require((capture is not None) == (args.profile == "browser-evidence"), "capture not authorized")
    with P["preflight_slot"]() as (docker, root, scratch):
        verify_tool(tool, policy)
        source, cache = scratch / "source", scratch / "cache"
        source.mkdir()
        cache.mkdir()
        P["snapshot_tree"](source, git, subtree)
        P["scoped_cache"]((source / "package-lock.json").read_bytes(), args.cache_seed, cache, policy)
        trial = {"SOURCE_HASH": P["archive_digest"](source), "CACHE_HASH": P["archive_digest"](cache),
                 "LOCK_HASH": policy["trial_lockfile_sha256"],
                 "CAPTURE_BYTES": policy["trial_capture_limit_bytes"]}
        if browser:
            trial.update(P["ARTIFACT_LIMITS"])
        authorize()
        result = P["run_probe"](docker, root.name, root / "pending",
                                {"/source": source, "/tool": tool, "/cache": cache}, script, policy, trial)
        browser_evidence = None
        if browser:
            result, files = result
            manifest = P["artifact_manifest"](files, policy, trial, script, binding=binding)
            with P["browser_input"](scratch, files, manifest) as (dist, manifest_sha):
                authorize()
                metrics = P["run_browser"](docker, root.name, root / "pending", dist, manifest,
                                           **({"capture": True} if capture is not None else {}))
                if capture is not None:
                    metrics, png = metrics
                mem, tasks, product, elapsed, probe = metrics
                browser_evidence = {"image": P["BROWSER_TRIAL"]["image_id"], "browser": product,
                                    "probeSha256": probe, "manifestSha256": manifest_sha,
                                    "memoryPeak": mem, "pidsPeak": tasks, "seconds": round(elapsed, 3)}
        require(read_receipt(args.receipt, args.receipt_sha256) == receipt
                and candidate_source(git, receipt) == subtree, "candidate drift")
        git("fsck", "--full", "--no-reflogs", "--no-dangling")
        verify_tool(tool, policy)
        require(profile(args.profile, P["policy"](), P["probe_script"](True)) == selected
                and P["archive_digest"](source) == trial["SOURCE_HASH"]
                and P["archive_digest"](cache) == trial["CACHE_HASH"], "profile/input drift")
    authorize()
    mem, tasks, throttled, elapsed = result
    evidence = {"version": "candidate-docker-preflight-v1", "status": "passed",
                "backend": "docker-only-preflight-v1", **binding,
                "build": {"image": policy["image_id"], "probeSha256": P["digest"](script.encode()),
                          "commandSha256": sha(policy["command"]), "invocationSha256": sha(P["settings"](policy) | trial),
                          "sourceSha256": trial["SOURCE_HASH"], "cacheSha256": trial["CACHE_HASH"],
                          "lockSha256": trial["LOCK_HASH"], "memoryPeak": mem, "pidsPeak": tasks,
                          "cpuThrottled": throttled, "seconds": round(elapsed, 3)}}
    if capture is not None:
        capture(png)
        browser_evidence["screenshot"] = {"name": P["SCREENSHOT_NAME"], "mediaType": "image/png",
                                          "sizeBytes": len(png), "sha256": P["digest"](png)}
    if browser:
        evidence["browser"] = browser_evidence
    return evidence


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    modes = parser.add_subparsers(dest="command", required=True)
    for mode in ("profile", "run"):
        sub = modes.add_parser(mode, allow_abbrev=False)
        sub.add_argument("profile", choices=("build", "browser", "browser-evidence") if mode == "profile" else ("build", "browser"))
        if mode == "run":
            for label in ("receipt", "node-distribution", "cache-seed"):
                sub.add_argument("--" + label, type=Path, required=True)
            sub.add_argument("--receipt-sha256", required=True)
            sub.add_argument("--profile-sha256", required=True)
    args = parser.parse_args()
    result = (profile(args.profile, P["policy"](), P["probe_script"](True))
              if args.command == "profile" else execute(args))
    print(canonical(result).decode("ascii"))


if __name__ == "__main__":
    try:
        main()
    except (Denied, OSError, ValueError, KeyError, TypeError, AttributeError, RuntimeError, binascii.Error,
            subprocess.SubprocessError) as error:
        print("candidate Docker preflight denied: " + (str(error) if isinstance(error, Denied)
                                                       else type(error).__name__), file=sys.stderr)
        sys.exit(1)
