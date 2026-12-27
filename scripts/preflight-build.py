#!/usr/bin/env python3
"""Operator-only, offline Build v1 control probe; fixed diagnostics or an exact frontend trial."""
import argparse
import base64
import binascii
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import shlex
import signal
import stat
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
POLICY = HERE.parent / "crates/script-runner/src/build-profile-v1.json"
CONTROLS = HERE / "preflight-container-controls.sh"
BROWSER = HERE / "preflight-browser-probe.sh"
NATIVE_MOUNT = HERE / "preflight-browser-native-mount.sh"
NATIVE_PROBE = HERE / "preflight-browser-native-probe.sh"
NATIVE_CHROMIUM = "6a2297d015a72696156d22a91d4eb03610d68d2504b4286d88954188d494a1a0"
BROWSER_DRIVER = HERE / "preflight-browser.mjs"
PROBE = HERE / "preflight-build-probe.sh"
SUITE = HERE / "preflight-build-suite.sh"
TRIAL_COMMIT = "98d2d994caba880f1405b0e05a02039a0061e45c"
TRIAL_TREE = "ae85b944310098ebf7fc47397926c491c1ebe3d6"
NODE22 = {
    "NODE_VERSION": "22.22.0",
    "NPM_VERSION": "10.9.4",
    "NODE_HASH": "1bec56ef7cfa9a76f3e0b7c0a87f220eb73f23102b9c0b4c7529a3f7c3ce7c31",
    "DIST_HASH": "255e042b3f2748ea16bbdfb6266e8642b64b4263413b20b40b936a4702e96dab",
}
ARCHIVE_ARGS = ("--sort=name", "--mtime=@0", "--owner=0", "--group=0", "--numeric-owner")
POLICY_HASH = "d53624db8fba1f1c7b345f96a63a84f4ac7a44e3a291ecf7916ca1b3d4604796"
MARKER = b"build-preflight-v1\n"
DOCKER = ("/usr/bin/docker", "--host", "unix:///var/run/docker.sock")
SETUP_TIMEOUT = 15
ARTIFACT_LIMITS = {
    "ARTIFACT_BYTES": 1536 * 1024,
    "ARTIFACT_FILE_BYTES": 1024 * 1024,
    "ARTIFACT_FILES": 128,
}
DIST_HEADER = b"build-dist-v1\n"
DIST_END = b"end-dist\n"
DIST_PATH = rb"[A-Za-z0-9_][A-Za-z0-9_.-]*(?:/[A-Za-z0-9_][A-Za-z0-9_.-]*){0,7}"


class Denied(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Denied(reason)


def command(argv, seconds, limit, env):
    """A combined byte cap and wall deadline, including a quiet/nonclosing pipe."""
    deadline = time.monotonic() + seconds
    with subprocess.Popen(argv, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, start_new_session=True) as child, selectors.DefaultSelector() as sel:
        try:
            sel.register(child.stdout, selectors.EVENT_READ)
            data = bytearray()
            while True:
                left = deadline - time.monotonic()
                require(left > 0 and sel.select(left), "command timed out")
                chunk = os.read(child.stdout.fileno(), min(65536, limit - len(data) + 1))
                if not chunk:
                    break
                data.extend(chunk)
                require(len(data) <= limit, "command exceeded output cap")
            try:
                status = child.wait(timeout=max(0, deadline - time.monotonic()))
            except subprocess.TimeoutExpired:
                raise Denied("command timed out") from None
        except BaseException:
            # This is only the local CLI group; container cleanup is separate.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            raise
    require(status == 0, "command failed")
    return bytes(data)


def policy():
    raw = POLICY.read_bytes()
    require(hashlib.sha256(raw).hexdigest() == POLICY_HASH, "Build policy drift")
    return json.loads(raw)


def control_env(p):
    return {
        "CPU_MAX": f"{p['cpu_quota_us']} {p['cpu_period_us']}",
        "MEMORY": p["memory_bytes"], "SWAP": p["swap_bytes"], "PIDS": p["pids"],
        "AS_KIB": p["address_space_bytes"] // 1024, "FSIZE_KIB": p["file_size_bytes"] // 1024,
        "NOFILE": p["open_files"], "RUN_AS": p["user"],
        "WORK_KIB": p["work_tmpfs_bytes"] // 1024, "SHM_KIB": p["shm_bytes"] // 1024,
    }


def settings(p):
    return control_env(p) | {
        "NODE_HASH": p["node_binary_sha256"], "NPM_HASH": p["npm_cli_sha256"],
        "DIST_HASH": p["node_distribution_tar_sha256"],
        "NODE_VERSION": p["node"], "NPM_VERSION": p["npm"],
    }


def git_command(*args, limit=1024 * 1024):
    return command(("/usr/bin/git", "--no-replace-objects", *args), SETUP_TIMEOUT, limit,
                   {"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_NO_LAZY_FETCH": "1",
                    "GIT_ALLOW_PROTOCOL": ""})


def snapshot(source):
    def git(*args):
        return git_command("-C", str(HERE.parent), *args)

    require(git("rev-parse", f"{TRIAL_COMMIT}:frontend").strip() == TRIAL_TREE.encode(),
            "pinned frontend tree unavailable")
    snapshot_tree(source, git, TRIAL_TREE)


def snapshot_tree(source, git, tree):
    """Materialize Git objects, not the index, working tree, filters or export attributes."""
    entries = git("ls-tree", "-rz", tree).split(b"\0")
    require(entries.pop() == b"" and 0 < len(entries) <= 4096, "invalid frontend tree")
    total = 0
    for entry in entries:
        meta, name = entry.decode().split("\t", 1)
        mode, kind, blob = meta.split()
        require(kind == "blob" and mode in ("100644", "100755")
                and re.fullmatch(r"[0-9a-f]{40}", blob), "unsupported frontend entry")
        require(all(re.fullmatch(r"[a-zA-Z0-9_.-]+", part) and
                    part not in (".", "..", ".git", "node_modules", "dist", ".npmrc")
                    for part in name.split("/")), "unsupported frontend path")
        path = source / name
        data = git("cat-file", "blob", blob)
        require(hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest() == blob,
                "frontend blob mismatch")
        total += len(data)
        require(total <= 16 * 1024 * 1024, "oversized frontend tree")
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("xb") as file:
            file.write(data)
        path.chmod(0o755 if mode == "100755" else 0o644)


def scoped_cache(lock, seed, dest, p):
    """Copy only content-addressed lockfile entries, not indexes, configs or logs."""
    require(hashlib.sha256(lock).hexdigest() == p["trial_lockfile_sha256"], "lockfile drift")
    require(seed.is_dir() and not seed.is_symlink(), "missing cache seed")
    entries = {}
    for name, entry in json.loads(lock)["packages"].items():
        if not name:
            continue
        integrity = entry.get("integrity", "")
        require(integrity.startswith("sha512-"), "unsupported cache integrity")
        digest = base64.b64decode(integrity[7:], validate=True)
        require(len(digest) == 64, "invalid cache integrity")
        entries[digest] = entries.get(digest, True) and entry.get("optional") is True
    total = 0
    for digest, optional in sorted(entries.items()):
        value = digest.hex()
        rel = Path("content-v2", "sha512", value[:2], value[2:4], value[4:])
        origin = seed / rel
        require(not origin.is_symlink() and origin.resolve().is_relative_to(seed.resolve()),
                "unsafe cache path")
        if optional and not origin.exists():
            continue  # npm decides which optional packages its platform actually needs.
        require(origin.is_file(), "required offline dependency missing")
        with origin.open("rb") as file:
            data = file.read(64 * 1024 * 1024 + 1)
        total += len(data)
        require(len(data) <= 64 * 1024 * 1024 and total <= 128 * 1024 * 1024,
                "oversized cache fixture")
        require(hashlib.sha512(data).digest() == digest, "offline dependency digest mismatch")
        target = dest / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        target.chmod(0o644)


def archive_digest(path):
    with tempfile.TemporaryFile() as tar:
        subprocess.run(("/usr/bin/tar", *ARCHIVE_ARGS, "-C", str(path), "-cf", "-", "."),
                       stdout=tar, stderr=subprocess.DEVNULL, check=True, timeout=SETUP_TIMEOUT,
                       env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
        tar.seek(0)
        digest = hashlib.sha256()
        for chunk in iter(lambda: tar.read(65536), b""):
            digest.update(chunk)
        return digest.hexdigest()


def probe_script(suite):
    return (SUITE.read_text() + "\n" if suite else "") + CONTROLS.read_text() + PROBE.read_text()


BROWSER_POLICY = HERE / "browser-seccomp.json"


def security_options(p):
    options = ["no-new-privileges"]
    if p.get("image_id") == BROWSER_TRIAL["image_id"]:
        raw = BROWSER_POLICY.read_bytes()
        require(digest(raw) == "f48e863c3ac026970ce47c4809118e2b56c45afe7f6f562ab0dbf349c6f08300",
                "Browser seccomp policy drift")
        options.append("seccomp=" + json.dumps(json.loads(raw), separators=(",", ":")))
    return options


def expected(p, inputs):
    return {
        "NetworkMode": "none", "PidMode": "", "IpcMode": "private",
        "CgroupnsMode": "private", "Privileged": False, "ReadonlyRootfs": True,
        "CapDrop": ["ALL"], "SecurityOpt": security_options(p),
        "AutoRemove": False, "PublishAllPorts": False,
        "RestartPolicy": {"Name": "no", "MaximumRetryCount": 0},
        "Memory": p["memory_bytes"], "MemorySwap": p["memory_bytes"] + p["swap_bytes"],
        "PidsLimit": p["pids"], "CpuQuota": p["cpu_quota_us"], "CpuPeriod": p["cpu_period_us"],
        "ShmSize": p["shm_bytes"], "Tmpfs": {
            "/work": f"rw,exec,nosuid,nodev,size={p['work_tmpfs_bytes']},mode=1777",
        },
        "Binds": None,
        "Mounts": [{"Type": "bind", "Source": str(host), "Target": guest,
                    "ReadOnly": True, "BindOptions": {"NonRecursive": True}}
                   for guest, host in inputs.items()],
        "Ulimits": [{"Name": name, "Hard": v, "Soft": v} for name, v in (
            ("fsize", p["file_size_bytes"]),
            ("nofile", p["open_files"]), ("core", p["core_bytes"]),
        )],
        "LogConfig": {"Type": "none", "Config": {}},
    }


def create_args(p, name, inputs, script, trial=None, *, base_env=None):
    e = expected(p, inputs)
    args = ["create", "--name", name, "--pull", "never", "--network", e["NetworkMode"],
            "--restart", "no", "--ipc", e["IpcMode"], "--cgroupns", e["CgroupnsMode"], "--read-only",
            "--user", p["user"], "--cap-drop", e["CapDrop"][0],
            "--security-opt", e["SecurityOpt"][0], "--log-driver", "none",
            "--entrypoint", "/usr/bin/env"]
    if len(e["SecurityOpt"]) == 2:
        args += ["--security-opt", "seccomp=" + str(BROWSER_POLICY)]
    for flag, key in [("cpu-quota", "CpuQuota"), ("cpu-period", "CpuPeriod"),
                      ("memory", "Memory"), ("memory-swap", "MemorySwap"),
                      ("pids-limit", "PidsLimit"), ("shm-size", "ShmSize")]:
        args += [f"--{flag}", str(e[key])]
    args += ["--tmpfs", "/work:" + e["Tmpfs"]["/work"]]
    for mount in e["Mounts"]:
        args += ["--mount", f"type=bind,source={mount['Source']},target={mount['Target']},"
                 "readonly,bind-recursive=disabled"]
    for u in e["Ulimits"]:
        args += ["--ulimit", f"{u['Name']}={u['Soft']}:{u['Hard']}"]
    return args + [p["image_id"], "-i", "PATH=/usr/bin:/bin"] + [
        f"{k}={v}" for k, v in ((settings(p) if base_env is None else base_env) | (trial or {})).items()
    ] + ["/usr/bin/timeout", "-k", str(p["inner_kill_grace_seconds"]),
         str(p["inner_deadline_seconds"]), "/bin/bash", "-c", script]


def canonical_json(value):
    return json.dumps(value, sort_keys=True)


def verify_container(info, p, ident, inputs, args):
    require(info.get("Id") == ident and info.get("Image") == p["image_id"], "image/container drift")
    cfg, hc = info["Config"], info["HostConfig"]
    require(cfg.get("User") == p["user"] and cfg.get("Entrypoint") == ["/usr/bin/env"]
            and cfg.get("Cmd") == args[args.index(p["image_id"]) + 1:], "tool invocation drift")
    for key, value in expected(p, inputs).items():
        actual = hc.get(key)
        if key in ("Mounts", "Ulimits") and isinstance(actual, list):
            require(sorted(map(canonical_json, actual)) == sorted(map(canonical_json, value)),
                    f"missing or mismatched container control: {key}")
        else:
            require(key in hc and actual == value, f"missing or mismatched container control: {key}")
    for key in ("CapAdd", "Devices", "DeviceRequests", "DeviceCgroupRules",
                "VolumesFrom", "PortBindings", "Links", "UTSMode",
                "GroupAdd"):
        require(not hc.get(key), f"unexpected container setting: {key}")
    mounts = info["Mounts"]
    require(len(mounts) == len(inputs), "unexpected mounts")
    for mount in mounts:
        dest = mount.get("Destination")
        require(dest in inputs and mount.get("Type") == "bind"
                and mount.get("Source") == str(inputs[dest]) and mount.get("RW") is False
                and mount.get("Propagation") == "rprivate", "mount isolation drift")
    require({m.get("Destination") for m in mounts} == inputs.keys(), "missing bind")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def decode_dist(output):
    require(output.startswith(DIST_HEADER), "missing artifact stream")
    pos, used, files = len(DIST_HEADER), 0, {}
    while not output.startswith(DIST_END, pos):
        end = output.find(b"\n", pos, pos + 272)
        require(end >= 0, "invalid artifact header")
        match = re.fullmatch(rb"(0|[1-9][0-9]{0,6}) ([0-9a-f]{64}) (" + DIST_PATH + rb")",
                             output[pos:end])
        require(match is not None, "invalid artifact entry")
        length, sha, name = match.groups()
        pos, size, name = end + 1, int(length), name.decode("ascii")
        used += size
        require(len(name) <= 192 and "node_modules" not in name.split("/")
                and (not files or name > next(reversed(files))),
                "unsafe, duplicate or unordered artifact path")
        require(len(files) < ARTIFACT_LIMITS["ARTIFACT_FILES"]
                and size <= ARTIFACT_LIMITS["ARTIFACT_FILE_BYTES"]
                and used <= ARTIFACT_LIMITS["ARTIFACT_BYTES"], "artifact size exceeded")
        data = output[pos:pos + size]
        require(len(data) == size and digest(data).encode("ascii") == sha, "artifact digest mismatch")
        files[name] = data
        pos += size
    require(files.get("index.html"), "missing artifact entrypoint")
    for name in files:
        require(not any(str(parent) in files for parent in Path(name).parents),
                "artifact file/directory conflict")
    return files, output[pos + len(DIST_END):]


def artifact_manifest(files, p, trial, script, *, binding=None):
    return json.dumps({
        "version": "build-browser-dist-v1",
        **({"commit": TRIAL_COMMIT, "tree": TRIAL_TREE} if binding is None else binding),
        "policySha256": POLICY_HASH,
        "image": p["image_id"], "probeSha256": digest(script.encode()),
        "invocation": settings(p) | trial, "command": p["command"],
        "files": {name: {"bytes": len(data), "sha256": digest(data)}
                  for name, data in files.items()},
    }, sort_keys=True, separators=(",", ":")).encode("ascii") + b"\n"


def verify_browser_input(root, manifest):
    """Use the trusted original manifest, never a digest read from the artifact slot."""
    entries = json.loads(manifest)["files"]
    require(root.lstat().st_mode == (stat.S_IFDIR | 0o700), "artifact layout drift")
    names = {"manifest.json", "dist"}
    for path in root.iterdir():
        require(path.name in names, "artifact layout drift")
        names.remove(path.name)
    require(not names, "artifact layout drift")

    def read(path, size):
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as file:
            st = os.fstat(file.fileno())
            require(stat.S_ISREG(st.st_mode) and st.st_nlink == 1
                    and stat.S_IMODE(st.st_mode) == 0o444 and st.st_size == size,
                    "artifact file metadata drift")
            data = file.read(size + 1)
            require(len(data) == size, "artifact size drift")
            return data

    require(read(root / "manifest.json", len(manifest)) == manifest, "artifact manifest drift")
    expected = {}
    for name, entry in entries.items():
        parts = name.split("/")
        for i, part in enumerate(parts):
            expected.setdefault(tuple(parts[:i]), {})[part] = entry if i + 1 == len(parts) else None

    def walk(path, parts):
        require(path.lstat().st_mode == (stat.S_IFDIR | 0o555), "artifact directory drift")
        missing = expected[parts].copy()
        for child in path.iterdir():
            require(child.name in missing, "unexpected artifact path")
            entry = missing.pop(child.name)
            if entry is None:
                walk(child, (*parts, child.name))
            else:
                require(digest(read(child, entry["bytes"])) == entry["sha256"], "artifact byte drift")
        require(not missing, "missing artifact path")

    walk(root / "dist", ())


@contextmanager
def browser_input(scratch, files, manifest):
    """A private one-use snapshot. Only dist is eligible for a read-only Browser bind."""
    with tempfile.TemporaryDirectory(prefix="browser-artifact-", dir=scratch) as path:
        root = Path(path)
        dist = root / "dist"
        dist.mkdir()
        for name, data in files.items():
            target = dist / name
            target.parent.mkdir(parents=True, exist_ok=True)
            with target.open("xb") as file:
                file.write(data)
            target.chmod(0o444)
        for directory, _, _ in os.walk(dist, topdown=False):
            Path(directory).chmod(0o555)
        (root / "manifest.json").write_bytes(manifest)
        (root / "manifest.json").chmod(0o444)
        verify_browser_input(root, manifest)
        try:
            yield dist, digest(manifest)
        finally:
            verify_browser_input(root, manifest)


def run_disposable(docker, name, pending, inputs, p, args, check_pins):
    require(not pending.exists(), "previous cleanup unconfirmed; inspect disposable container first")
    # Name is deterministic under an exclusive lock. Never remove a pre-existing
    # container or an unknown create result; quarantine uncertain setup instead.
    require(not docker("ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$").strip(),
            "pre-existing disposable container")
    pending.touch(mode=0o600, exist_ok=False)
    ident = docker(*args).decode("ascii").strip()
    require(re.fullmatch("[a-f0-9]{64}", ident), "unconfirmed create")
    try:
        pending.write_text(ident + "\n")
        def inspect():
            info, = json.loads(docker("inspect", "--type", "container", ident))
            verify_container(info, p, ident, inputs, args)
            return info["State"]

        require(inspect().get("Status") == "created", "container already started")
        check_pins()
        started = time.monotonic()
        output = docker("start", "--attach", ident, seconds=p["outer_deadline_seconds"],
                        limit=p["trial_capture_limit_bytes"])
        elapsed = time.monotonic() - started
        state = inspect()
        require(state.get("Status") == "exited" and state.get("ExitCode") == 0
                and state.get("OOMKilled") is False and state.get("Pid") == 0, "unclean probe exit")
        check_pins()
    finally:
        docker("rm", "--force", ident, seconds=p["outer_kill_grace_seconds"])
        require(not docker("ps", "-aq", "--no-trunc", "--filter", f"id={ident}").strip()
                and not docker("ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$").strip(),
                "cleanup unconfirmed")
        pending.unlink()
    return output, elapsed


def run_probe(docker, name, pending, inputs, script, p, trial=None):
    def check_pins():
        require(policy() == p and probe_script(trial is not None) == script, "policy/probe drift")

    args = create_args(p, name, inputs, script, trial)
    output, elapsed = run_disposable(docker, name, pending, inputs, p, args, check_pins)
    export = trial is not None and "ARTIFACT_BYTES" in trial
    files, output = decode_dist(output) if export else (None, output)
    match = re.fullmatch(rb"memory_peak=([1-9][0-9]*) pids_peak=([1-9][0-9]*) "
                         rb"cpu_throttled=([0-9]+)\n" + MARKER, output) if trial else None
    if trial:
        require(match is not None, "effective frontend suite failed")
        mem, tasks, _ = map(int, match.groups())
        require(mem <= p["memory_bytes"] and tasks <= p["pids"], "inconsistent resource peaks")
    else:
        require(output == MARKER, "effective probe failed")
    if trial:
        metrics = (*map(int, match.groups()), elapsed)
        return (metrics, files) if export else metrics
    return None


# Trial envelope only: not a measured/versioned Factory profile or a grant.
BROWSER_TRIAL = {
    "image_id": "sha256:35524db2ea7f14c0c4a6a5639fb8b6996144e873b1b9ac0ccbba3577c382a40d",
    "user": "1000:1000", "cpu_quota_us": 200000, "cpu_period_us": 100000,
    "memory_bytes": 1024**3, "swap_bytes": 0, "pids": 192,
    "address_space_bytes": 2 * 1024**4, "file_size_bytes": 64 * 1024**2,
    "open_files": 1024, "core_bytes": 0,
    "work_tmpfs_bytes": 256 * 1024**2, "shm_bytes": 128 * 1024**2,
    "inner_deadline_seconds": 60, "inner_kill_grace_seconds": 5,
    "outer_deadline_seconds": 72, "outer_kill_grace_seconds": 10,
    "trial_capture_limit_bytes": 4096,
}


def browser_probe_script():
    return CONTROLS.read_text() + BROWSER.read_text()


SCREENSHOT_LIMIT = 512 * 1024
SCREENSHOT_NAME = "review.png"


def browser_probe(capture=False):
    script, driver = browser_probe_script(), BROWSER_DRIVER.read_text()
    p = BROWSER_TRIAL
    if capture:
        # Keep the text-only and native probes byte-for-byte compatible. These
        # exact hooks fail closed if the shared driver changes shape.
        def insert(before, body):
            nonlocal driver
            require(driver.count(before) == 1, "Browser capture hook drift")
            driver = driver.replace(before, body + before)

        insert("  assert.ok(!(await page('Page.navigate', {url: origin", """  await page('Emulation.setDeviceMetricsOverride', {
    width: 960, height: 640, deviceScaleFactor: 1, mobile: false,
  });
""")
        insert("  await call('Browser.close');", """  const {data} = await page('Page.captureScreenshot', {
    format: 'png', fromSurface: true, captureBeyondViewport: false,
    clip: {x: 0, y: 0, width: 960, height: 640, scale: 1},
  });
  const png = Buffer.from(data, 'base64');
  assert.ok(png.length > 0 && png.length <= 512 * 1024);
  writeFileSync('/work/review.png', png, {flag: 'wx', mode: 0o600});
""")
        driver = "import {writeFileSync} from 'node:fs';\n" + driver
        script += """
test -f /work/review.png && test ! -L /work/review.png || exit 1
size=$(stat -c '%s' /work/review.png)
test "$size" -gt 0 && test "$size" -le 524288 || exit 1
printf 'browser-png-v1 %s\\n' "$size"
cat /work/review.png
"""
        p = p | {"trial_capture_limit_bytes": SCREENSHOT_LIMIT + 4096}
    return p, script, driver


def browser_probe_identity(p, script, driver):
    return digest(canonical_json({"trial": p, "shell": script, "driver": driver,
                                  "security": security_options(p)}).encode())


def split_browser_capture(output):
    metrics, marker, frame = output.partition(b"browser-rendered-v1\n")
    length, separator, png = frame.partition(b"\n")
    match = re.fullmatch(rb"browser-png-v1 ([1-9][0-9]{0,5})", length)
    require(marker and separator and match and len(png) == int(match[1])
            and len(png) <= SCREENSHOT_LIMIT and png.startswith(b"\x89PNG\r\n\x1a\n"),
            "invalid Browser capture frame")
    return metrics + marker, png


def run_browser(docker, name, pending, dist, manifest, *, capture=False):
    p, script, driver = browser_probe(capture)
    inputs = {"/dist": dist}

    def check_pins():
        require(browser_probe(capture) == (p, script, driver),
                "Browser probe drift")
        verify_browser_input(dist.parent, manifest)

    env = control_env(p) | {"BUILD_MANIFEST": manifest.decode("ascii"),
                            "BUILD_MANIFEST_SHA256": digest(manifest), "BROWSER_DRIVER": driver}
    args = create_args(p, name, inputs, script, base_env=env)
    output, elapsed = run_disposable(docker, name, pending, inputs, p, args, check_pins)
    require(output != b"browser-namespace-unavailable\n",
            "Browser readiness rejected: nested user/PID/network namespace check failed")
    identity = browser_probe_identity(p, script, driver)
    if capture:
        output, png = split_browser_capture(output)
        return browser_result(output, elapsed, identity), png
    return browser_result(output, elapsed, identity)


def browser_result(output, elapsed, identity):
    p = BROWSER_TRIAL
    match = re.fullmatch(rb"memory_peak=([1-9][0-9]*) pids_peak=([1-9][0-9]*)\n"
                         rb"((?:Headless)?Chrome/[0-9]+(?:[.][0-9]+){3})\n"
                         rb"browser-rendered-v1\n", output)
    require(match is not None, "rendered Browser probe failed")
    mem, tasks = map(int, match.group(1, 2))
    require(mem <= p["memory_bytes"] and tasks <= p["pids"], "inconsistent Browser peaks")
    return mem, tasks, match[3].decode("ascii"), elapsed, identity


def native_cpu_list(allowed):
    cpus = sorted(allowed)[:2]
    require(cpus, "native Browser affinity unavailable")
    if len(cpus) == 2 and cpus[1] == cpus[0] + 1:
        return f"{cpus[0]}-{cpus[1]}"
    return ",".join(map(str, cpus))


def native_service(unit, pending, argv, env, *, cpu_list, system_manager=False):
    p = BROWSER_TRIAL
    uid = os.getuid()
    slice_path = ("/system.slice" if system_manager else
                  f"/user.slice/user-{uid}.slice/user@{uid}.service/app.slice")
    cg = Path(f"/sys/fs/cgroup{slice_path}/{unit}")
    manager = ("--system",) if system_manager else ("--user",)
    identity = (f"--uid={uid}", f"--gid={os.getgid()}") if system_manager else ()
    systemctl = ("/usr/bin/systemctl", *manager, "--no-ask-password")
    stop_grace = p["outer_kill_grace_seconds"]

    def absent():
        return command((*systemctl, "show", "--property=LoadState", "--value", unit),
                       stop_grace, 256, env) == b"not-found\n" and not cg.exists()

    require(not pending.exists(), "previous native Browser cleanup unconfirmed")
    require(absent(), "pre-existing native Browser unit or cgroup")
    with pending.open("x") as file:
        os.fchmod(file.fileno(), 0o600)
        file.write(f"{manager[0]} {unit}\n")
    try:
        start = time.monotonic()
        output = command((
            "/usr/bin/systemd-run", *manager, "--no-ask-password", "--quiet", "--wait",
            "--pipe", "--collect", f"--slice={slice_path.rsplit('/', 1)[1]}", f"--unit={unit}",
            *identity,
            "-p", "Type=exec", "-p", f"CPUAffinity={cpu_list}",
            "-p", f"CPUQuota={p['cpu_quota_us'] * 100 // p['cpu_period_us']}%",
            "-p", f"CPUQuotaPeriodSec={p['cpu_period_us']}us",
            "-p", f"MemoryMax={p['memory_bytes']}", "-p", f"MemorySwapMax={p['swap_bytes']}",
            "-p", f"TasksMax={p['pids']}", "-p", "NoNewPrivileges=yes",
            "-p", f"LimitNOFILE={p['open_files']}", "-p", f"LimitFSIZE={p['file_size_bytes']}",
            "-p", f"LimitCORE={p['core_bytes']}", "-p", "OOMPolicy=stop",
            "-p", f"RuntimeMaxSec={p['inner_deadline_seconds']}",
            "-p", f"TimeoutStopSec={p['inner_kill_grace_seconds']}",
            "-p", "KillMode=control-group", *argv,
        ), p["outer_deadline_seconds"], p["trial_capture_limit_bytes"], env)
        elapsed = time.monotonic() - start
    finally:
        # systemd-run can exit before the manager finishes collecting the unit.
        if not absent():
            if cg.exists():
                command((*systemctl, "stop", unit), stop_grace, 1024, env)
            deadline = time.monotonic() + stop_grace
            while not absent():
                require(time.monotonic() < deadline, "native Browser cleanup unconfirmed")
                time.sleep(0.05)
        pending.unlink()
    return output, elapsed


def check_native_tools(node, chrome, node_hash):
    require(node.is_file() and not node.is_symlink(), "invalid native Node binary")
    h = hashlib.sha256()
    with node.open("rb") as file:
        for chunk in iter(lambda: file.read(65536), b""):
            h.update(chunk)
    require(h.hexdigest() == node_hash, "native Node binary drift")
    require(chrome.is_dir() and chrome.name == "chromium-1248" and not chrome.is_symlink(),
            "requires a trusted chromium-1248 distribution")
    require(archive_digest(chrome) == NATIVE_CHROMIUM, "native Chromium distribution drift")


def native_browser_result(output, elapsed, identity):
    diagnostics = {
        b"native-cgroup-unavailable\n": "missing effective cgroup controllers or telemetry",
        b"native-affinity-mismatch\n": "effective CPU affinity mismatch",
        b"native-pids-events-invalid\n": "invalid pids.events telemetry",
        b"native-pids-exhausted\n": "pids controller rejected a task (pids.events max)",
        b"native-driver-timeout\n": "driver watchdog expired or driver was killed",
        b"native-driver-sandbox\n": "sandbox assertion timed out",
        b"native-driver-operations\n": "operations assertion timed out",
        b"native-driver-automation\n": "automation assertion timed out",
        b"native-driver-failed\n": "driver did not complete successfully",
    }
    if output in diagnostics:
        raise Denied(f"native Browser rejected: {diagnostics[output]}")
    return browser_result(output, elapsed, identity)


def run_native_browser(root, dist, manifest, node, chrome, node_hash, *, system_manager=False):
    require(sys.platform == "linux" and os.uname().machine == "x86_64" and
            (os.getuid(), os.getgid()) == (1000, 1000),
            "native trial requires the pinned Linux amd64 operator identity (1000:1000)")
    p = {k: v for k, v in BROWSER_TRIAL.items() if k != "image_id"}
    cpu_list = native_cpu_list(os.sched_getaffinity(0))
    settings = control_env(p) | {"BUILD_MANIFEST_SHA256": digest(manifest),
                                 "NATIVE_CPU_LIST": cpu_list}
    exports = "".join(f"{k}={shlex.quote(str(v))}\n" for k, v in sorted(settings.items()))
    launcher = digest(Path(__file__).read_bytes())
    controls = CONTROLS.read_text()
    native = NATIVE_PROBE.read_text()
    mount, driver = NATIVE_MOUNT.read_text(), BROWSER_DRIVER.read_text()
    script = controls + exports + native
    identity = digest(canonical_json({"backend": "bubblewrap-native-v1", "trial": p,
                                      "manager": "system" if system_manager else "user",
                                      "cpuAffinity": cpu_list,
                                      "launcherSha256": launcher, "controls": controls,
                                      "probe": native, "mount": mount,
                                      "driver": driver, "node": node_hash,
                                      "chromium": NATIVE_CHROMIUM}).encode())
    env = {"PATH": "/usr/bin:/bin", "XDG_RUNTIME_DIR": f"/run/user/{os.getuid()}", "LANG": "C.UTF-8"}
    verify_browser_input(dist.parent, manifest)
    check_native_tools(node, chrome, node_hash)
    with tempfile.TemporaryDirectory(prefix="native-browser-", dir=dist.parent.parent) as tmp:
        slot = Path(tmp)
        for name, data in {"manifest.json": manifest, "mount.sh": mount.encode(),
                           "probe.sh": script.encode(), "driver.mjs": driver.encode()}.items():
            file = slot / name
            file.write_bytes(data)
            file.chmod(0o444)
        (slot / "work").mkdir()
        (slot / "shm").mkdir()
        unit = f"{root.name}-browser.service"
        argv = ("/usr/bin/env", "-i", "PATH=/usr/bin:/bin", "LANG=C.UTF-8",
                "/usr/bin/unshare", "-Ur", "-m", "--propagation", "private",
                "/bin/bash", str(slot / "mount.sh"), str(slot), str(dist), str(node),
                str(chrome), unit, "system" if system_manager else "user")
        try:
            output, elapsed = native_service(unit, root / "native-pending", argv, env,
                                             cpu_list=cpu_list, system_manager=system_manager)
        except Denied as error:
            raise Denied(f"native Browser service rejected: {error}") from None
    require(digest(Path(__file__).read_bytes()) == launcher, "native Browser launcher drift")
    check_native_tools(node, chrome, node_hash)
    verify_browser_input(dist.parent, manifest)
    return native_browser_result(output, elapsed, identity)


def acquire_lock(lock):
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        raise Denied("another Build preflight is active") from None


def pinned_tool(path, p):
    tool = path.resolve(strict=True)
    require(tool.is_dir() and tool.parent == Path("/tmp") and tool.stat().st_uid == os.getuid()
            and re.fullmatch(r"autofactum-build-tool-fixture[.][a-zA-Z0-9]+", tool.name),
            "requires an operator-owned disposable Node copy under /tmp")
    require(os.getuid() != 0 and p["concurrency"] == 1, "requires one non-root operator")
    return tool


@contextmanager
def preflight_slot():
    # No inherited credential helpers, remote Docker context, or proxy env.
    def docker(*args, seconds=SETUP_TIMEOUT, limit=128 * 1024):
        return command((*DOCKER, *args), seconds, limit, {"HOME": str(root), "PATH": "/usr/bin:/bin",
                                                         "AUTOFACUM_PREFLIGHT_HOST_SENTINEL": "fixture"})

    root = Path(f"/tmp/autofactum-build-preflight-{os.getuid()}")
    root.mkdir(mode=0o700, exist_ok=True)
    st = root.lstat()
    require(not root.is_symlink() and st.st_uid == os.getuid() and st.st_mode & 0o777 == 0o700,
            "unsafe lock directory")
    with (root / "lock").open("a") as lock, tempfile.TemporaryDirectory(dir=root) as tmp:
        acquire_lock(lock)
        require(not (root / "native-pending").exists(),
                "previous native Browser cleanup unconfirmed; inspect unit first")
        yield docker, root, Path(tmp)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("node_distribution", type=Path,
                        help="operator-controlled disposable copy of the pinned trial distribution")
    parser.add_argument("--cache-seed", type=Path,
                        help="run the pinned frontend suite using this local content-v2 parent")
    parser.add_argument("--verify-browser-artifact", action="store_true",
                        help="verify the exact Build v1 dist handoff; do not launch a browser")
    browser = parser.add_mutually_exclusive_group()
    browser.add_argument("--render-browser", action="store_true",
                        help="opt in to disposable Chromium against the verified Build v1 handoff")
    browser.add_argument("--render-browser-native", type=Path, metavar="CHROMIUM_1248",
                         help="opt in to Bubblewrap and a bounded transient user service (no fallback)")
    parser.add_argument("--native-system-manager", action="store_true",
                        help="explicitly use existing noninteractive system-manager authorization")
    parser.add_argument("--compare-node22", action="store_true",
                        help="separate Node 22 feasibility trial under the same controls")
    parser.add_argument("--node22-inline-wasm-checks", action="store_true",
                        help="compare using Node 22 inline WebAssembly bounds checks")
    args = parser.parse_args()
    require(not args.native_system_manager or args.render_browser_native,
            "--native-system-manager requires --render-browser-native")
    require(not args.node22_inline_wasm_checks or args.compare_node22,
            "inline Wasm comparison requires --compare-node22")
    suite = args.cache_seed is not None
    require(suite or not args.compare_node22, "Node 22 comparison requires a cache seed")
    handoff = args.verify_browser_artifact or args.render_browser or args.render_browser_native
    require(not handoff or (suite and not args.compare_node22),
            "artifact handoff requires the exact Build v1 cache and toolchain")
    p, script = policy(), probe_script(suite)
    tool = pinned_tool(args.node_distribution, p)
    with preflight_slot() as (docker, root, scratch):
        inputs = {"/tool": tool, "/source": scratch / "source", "/cache": scratch / "cache"}
        for guest in ("/source", "/cache"):
            inputs[guest].mkdir(mode=0o755)
            if not suite:
                (inputs[guest] / "fixture").write_text(guest[1:] + "\n")
        trial = None
        if suite:
            source, cache = inputs["/source"], inputs["/cache"]
            snapshot(source)
            scoped_cache((source / "package-lock.json").read_bytes(), args.cache_seed, cache, p)
            trial = {
                "SOURCE_HASH": archive_digest(source), "CACHE_HASH": archive_digest(cache),
                "LOCK_HASH": p["trial_lockfile_sha256"], "CAPTURE_BYTES": p["trial_capture_limit_bytes"],
            } | (NODE22 if args.compare_node22 else {})
            if args.node22_inline_wasm_checks:
                trial["NODE_OPTIONS"] = "--disable-wasm-trap-handler"
        if handoff:
            trial.update(ARTIFACT_LIMITS)
        result = run_probe(docker, root.name, root / "pending", inputs, script, p, trial)
        manifest_sha = browser_result = None
        if handoff:
            result, files = result
            manifest = artifact_manifest(files, p, trial, script)
            with browser_input(scratch, files, manifest) as (dist, manifest_sha):
                require(policy() == p and probe_script(True) == script, "policy/probe drift")
                if args.render_browser:
                    browser_result = run_browser(docker, root.name, root / "pending", dist, manifest)
                if args.render_browser_native:
                    browser_result = run_native_browser(root, dist, manifest, tool / "bin/node",
                                                        args.render_browser_native.absolute(),
                                                        p["node_binary_sha256"],
                                                        system_manager=args.native_system_manager)
    if browser_result:
        mem, tasks, product, elapsed, identity = browser_result
        backend = (f"backend=bubblewrap-native-v1 manager={'system' if args.native_system_manager else 'user'} "
                   f"chromium_sha256={NATIVE_CHROMIUM} "
                   f"node_sha256={p['node_binary_sha256']}" if args.render_browser_native
                   else f"image={BROWSER_TRIAL['image_id']}")
        print(f"Rendered Browser interaction passed and cleaned up; manifest_sha256={manifest_sha} "
              f"probe_sha256={identity} {backend} browser={product} "
              f"memory_peak={mem} pids_peak={tasks} seconds={elapsed:.1f}")
    elif manifest_sha:
        print(f"Browser input verified and removed; manifest_sha256={manifest_sha} "
              f"files={len(files)} bytes={sum(map(len, files.values()))}; no browser launched")
    if result:
        mem, tasks, throttled, elapsed = result
        version = "Node 22 compatibility-only" if args.compare_node22 else "Build v1 Node 24"
        if args.node22_inline_wasm_checks:
            version += " (inline Wasm bounds checks)"
        print(f"{version} frontend suite passed; commit={TRIAL_COMMIT} tree={TRIAL_TREE} "
              f"lock={trial['LOCK_HASH']} source={trial['SOURCE_HASH']} cache={trial['CACHE_HASH']} "
              f"memory_peak={mem} pids_peak={tasks} cpu_throttled={throttled} seconds={elapsed:.1f}")
    else:
        print("Build v1 disposable control probe passed")
    print("Build and Browser remain unavailable")


if __name__ == "__main__":
    try:
        main()
    except (Denied, OSError, ValueError, KeyError, TypeError, binascii.Error, subprocess.SubprocessError) as error:
        print("preflight denied: " + (str(error) if isinstance(error, Denied)
                                     else type(error).__name__), file=sys.stderr)
        sys.exit(1)
