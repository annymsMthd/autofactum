"""Trusted operator adapter for the exact Rust/SQL candidate handoff."""
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
POLICY = ROOT / "crates/script-runner/src/rust-sql-handoff-v1.json"
ASSETS = [POLICY, Path(__file__), ROOT / "scripts/run-offline-candidate-docker.py",
          ROOT / "scripts/preflight-rust.py", ROOT / "scripts/preflight-sql.py",
          ROOT / "scripts/preflight-sql-suite.sh"]


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def assets_sha256():
    value = hashlib.sha256()
    for path in ASSETS:
        raw = path.read_bytes()
        value.update(len(raw).to_bytes(8, "big"))
        value.update(raw)
    return value.hexdigest()


def profile():
    return {"name": "rust-sql-v1", "version": 1, "policySha256": digest(POLICY.read_bytes())}


def git(repo, *args, data=None):
    return subprocess.run(
        ("/usr/bin/git", "--no-replace-objects", "-c", "core.hooksPath=/dev/null",
         "-C", str(repo), *args), input=data, capture_output=True, check=True, timeout=60,
        env={"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1",
             "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_ALLOW_PROTOCOL": "file"},
    ).stdout.strip().decode("ascii")


def preflight(trusted, require):
    p = json.loads(POLICY.read_bytes())
    require(trusted is not None and trusted.is_absolute() and trusted == trusted.resolve()
            and git(trusted, "rev-parse", "HEAD") == p["trustedCommit"]
            and git(trusted, "rev-parse", "HEAD^{tree}") == p["trustedTree"],
            "independent trusted SQL checkout unavailable")
    validators = {}
    for kind, root in (("rust", ROOT), ("sql", trusted)):
        driver = root / f"scripts/preflight-{kind}.py"
        raw = driver.read_bytes()
        require(digest(raw) == p[kind]["driver"], "validator driver drift")
        # Execute the checked bytes, not a second read of the file.
        validator = {"__file__": str(driver), "__name__": "trusted_validator"}
        exec(compile(raw, str(driver), "exec"), validator)
        policy, pin, _, suite = validator["load_policy"]()
        require(pin == p[kind]["profile"] and suite == p[kind]["suite"]
                and digest(json.dumps(policy["command"], separators=(",", ":")).encode())
                    == p[kind]["command"], "validator policy drift")
        for key in ("image_id", "postgres_image_id"):
            validator["inspect"](policy[key], validator["time"].monotonic() + 30)
        validators[kind] = validator
    return p, validators


def execute(args, request, authorize, require):
    receipt = request["candidate"]
    p, v = preflight(args.trusted_checkout, require)
    staged = args.receipt.parent / "git"
    base, tree = receipt["identity"]["base_sha"], receipt["tree_sha"]
    require(staged.is_dir() and not staged.is_symlink(), "missing verified staging store")
    with tempfile.TemporaryDirectory(prefix="autofactum-mixed-") as tmp:
        repo = Path(tmp)
        git(repo, "init", "--bare", "--object-format=sha1", "--template=")
        git(repo, "fetch", "--no-tags", "--no-recurse-submodules", "--", str(staged),
            "refs/autofactum/base:refs/autofactum/base",
            "refs/autofactum/candidate:refs/autofactum/candidate")
        require(git(repo, "rev-parse", "refs/autofactum/base^{commit}") == base
                and git(repo, "rev-parse", "refs/autofactum/candidate^{tree}") == tree,
                "staged refs drift")
        author = "Candidate <candidate@invalid> 946684800 +0000"
        body = (f"tree {tree}\nparent {base}\nauthor {author}\ncommitter {author}\n\n"
                f"Exact staged candidate {request['grantId']} {request['receiptSha256']}\n")
        commit = git(repo, "hash-object", "-w", "-t", "commit", "--stdin", data=body.encode("ascii"))
        require(commit == request["mixedCommit"], "synthetic candidate commit drift")
        git(repo, "update-ref", "HEAD", commit)
        git(repo, "fsck", "--full", "--no-reflogs", "--no-dangling")
        result = {}
        for kind in ("rust", "sql"):
            authorize()
            # No raw candidate output in the handoff or coordinator logs.
            if kind == "rust":
                proof = v[kind]["execute"](repo, commit, extract=v["sql"]["snapshot"], diagnostics=False)
            else:
                proof = v[kind]["execute"](repo, commit, p["trustedCommit"])
            require(proof["treeSha"] == tree and proof["commit"] == commit, "tested tree drift")
            result[kind] = proof
        authorize()
        return result
