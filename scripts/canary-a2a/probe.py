#!/usr/bin/env python3
"""Prepare a minimal A2A prompt or verify output offline against the real schema."""
import argparse
import copy
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
CHECK = Path(__file__).with_name("check.rs")
REPO = "annymsMthd/autofactum"
BASE = "fbf1af5163d060a6a3baffd9257e76f844ed38de"
TARGET = "frontend/index.html"
VERSION = "autofactum.dev/implementation-artifact/v1alpha1"
OLD = "Autofactum Factory Floor"
NEW = "Atelier de production d’Autofactum"


def pinned_file():
    return subprocess.check_output(["git", "--no-replace-objects", "cat-file", "blob", f"{BASE}:{TARGET}"], cwd=ROOT)


def prompt():
    original = pinned_file()
    snippet = f"    <title>{OLD}</title>"
    data = {
        "repository": REPO, "baseSha": BASE, "path": TARGET,
        "originalSha256": hashlib.sha256(original).hexdigest(),
        "snippet": snippet, "snippetStartByte": original.index(snippet.encode()),
    }
    return (
        "Synthetic canary: localize only the Factory Floor browser tab title to French. "
        f"Set it to exactly {NEW!r}, without changing the HTML tags or any other bytes. "
        "Use only this pinned read-only snippet. Do not call tools or execute anything. "
        f"Return bare JSON ({VERSION}) with apiVersion, repository, baseSha and changes. "
        "Return exactly one change with kind patch, path, originalSha256, and one edit "
        "with start, end, expected, replacement. Start/end are zero-based half-open "
        "UTF-8 byte offsets in the full original file, not snippet-relative. "
        "Omit reviewArtifacts. No markdown or commentary.\n"
        + json.dumps(data, ensure_ascii=False)
    )


def build(directory):
    artifacts = subprocess.check_output(
        ["cargo", "build", "--locked", "--offline", "-p", "autofactum-workflow-schema",
         "--message-format=json-render-diagnostics"],
        cwd=ROOT,
    )
    libraries = [
        Path(name)
        for line in artifacts.splitlines()
        if (record := json.loads(line)).get("reason") == "compiler-artifact"
        and record["target"]["name"] == "autofactum_workflow_schema"
        for name in record["filenames"] if name.endswith(".rlib")
    ]
    if len(libraries) != 1:
        raise SystemExit("Could not identify the workflow-schema library artifact")
    library = libraries[0]
    executable = Path(directory) / "check"
    subprocess.run(
        ["rustc", "--edition=2024", str(CHECK), "--extern",
         f"autofactum_workflow_schema={library}", "-L", f"dependency={library.parent / 'deps'}",
         "-o", str(executable)], cwd=ROOT, check=True,
    )
    return executable


def self_test(executable):
    original = pinned_file()
    start = original.index(OLD.encode())
    valid = {
        "apiVersion": VERSION, "repository": REPO, "baseSha": BASE,
        "changes": [{
            "kind": "patch", "path": TARGET,
            "originalSha256": hashlib.sha256(original).hexdigest(),
            "edits": [{"start": start, "end": start + len(OLD.encode()),
                       "expected": OLD, "replacement": NEW}],
        }],
    }

    def run(label, value, expected):
        result = subprocess.run(
            [executable], cwd=ROOT, input=json.dumps(value).encode(),
            capture_output=True,
        )
        if result.returncode != (0 if expected is None else 1) or (
            expected is not None and result.stderr != f"FAIL: {expected}\n".encode()
        ):
            raise SystemExit(f"Self-test failed: {label}; expected {expected or 'pass'}")
        print(f"PASS: {label}")

    run("valid offline fixture", valid, None)
    for label, field, value, code in [
        ("old version", "apiVersion", "v0", "unsupported_version"),
        ("wrong base", "baseSha", "0" * 40, "base_drift"),
        ("unknown field", "unexpected", True, "malformed_manifest"),
    ]:
        run(label, valid | {field: value}, code)
    for label, path, digest, code in [
        ("unapproved path", "frontend/src/App.tsx", valid["changes"][0]["originalSha256"], "policy_denied"),
        ("wrong source digest", TARGET, "0" * 64, "source_mismatch"),
    ]:
        variant = copy.deepcopy(valid)
        variant["changes"][0].update(path=path, originalSha256=digest)
        run(label, variant, code)
    variant = copy.deepcopy(valid)
    variant["changes"][0]["edits"][0].update(replacement="Unexpected")
    run("unapproved replacement", variant, "policy_denied")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["prompt", "check", "self-test"])
    args = parser.parse_args()
    if args.action == "prompt":
        print(prompt())
        return
    with tempfile.TemporaryDirectory(prefix="autofactum-a2a-check-") as scratch:
        executable = build(scratch)
        if args.action == "self-test":
            self_test(executable)
        else:
            sys.exit(subprocess.run([executable], cwd=ROOT).returncode)


if __name__ == "__main__":
    main()
