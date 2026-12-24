#!/usr/bin/env python3
"""Operator-only, offline Build v1 control probe; never runs candidate code."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import signal
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
POLICY = HERE.parent / "crates/script-runner/src/build-profile-v1.json"
PROBE = HERE / "preflight-build-probe.sh"
POLICY_HASH = "d53624db8fba1f1c7b345f96a63a84f4ac7a44e3a291ecf7916ca1b3d4604796"
MARKER = b"build-preflight-v1\n"
DOCKER = ("/usr/bin/docker", "--host", "unix:///var/run/docker.sock")
SETUP_TIMEOUT = 15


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


def settings(p):
    return {
        "CPU_MAX": f"{p['cpu_quota_us']} {p['cpu_period_us']}",
        "MEMORY": p["memory_bytes"], "SWAP": p["swap_bytes"], "PIDS": p["pids"],
        "AS_KIB": p["address_space_bytes"] // 1024, "FSIZE_KIB": p["file_size_bytes"] // 1024,
        "NOFILE": p["open_files"], "RUN_AS": p["user"],
        "WORK_KIB": p["work_tmpfs_bytes"] // 1024, "SHM_KIB": p["shm_bytes"] // 1024,
        "NODE_HASH": p["node_binary_sha256"], "NPM_HASH": p["npm_cli_sha256"],
        "DIST_HASH": p["node_distribution_tar_sha256"],
        "NODE_VERSION": p["node"], "NPM_VERSION": p["npm"],
    }


def expected(p, inputs):
    return {
        "NetworkMode": "none", "PidMode": "", "IpcMode": "private",
        "CgroupnsMode": "private", "Privileged": False, "ReadonlyRootfs": True,
        "CapDrop": ["ALL"], "SecurityOpt": ["no-new-privileges"],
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


def create_args(p, name, inputs, script):
    e = expected(p, inputs)
    args = ["create", "--name", name, "--pull", "never", "--network", e["NetworkMode"],
            "--restart", "no", "--ipc", e["IpcMode"], "--cgroupns", e["CgroupnsMode"], "--read-only",
            "--user", p["user"], "--cap-drop", e["CapDrop"][0],
            "--security-opt", e["SecurityOpt"][0], "--log-driver", "none",
            "--entrypoint", "/usr/bin/env"]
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
        f"{k}={v}" for k, v in settings(p).items()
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


def run_probe(docker, name, pending, inspect_inputs, script, p):
    require(not pending.exists(), "previous cleanup unconfirmed; inspect disposable container first")
    # Name is deterministic under an exclusive lock. Never remove a pre-existing
    # container or an unknown create result; quarantine uncertain setup instead.
    require(not docker("ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$").strip(),
            "pre-existing disposable container")
    args = create_args(p, name, inspect_inputs, script)
    pending.touch(mode=0o600, exist_ok=False)
    ident = docker(*args).decode("ascii").strip()
    require(re.fullmatch("[a-f0-9]{64}", ident), "unconfirmed create")
    try:
        pending.write_text(ident + "\n")
        def inspect():
            info, = json.loads(docker("inspect", "--type", "container", ident))
            verify_container(info, p, ident, inspect_inputs, args)
            return info["State"]

        require(inspect().get("Status") == "created", "container already started")
        require(policy() == p and PROBE.read_text() == script, "policy/probe drift")
        require(docker("start", "--attach", ident, seconds=p["outer_deadline_seconds"],
                       limit=p["trial_capture_limit_bytes"]) == MARKER, "effective probe failed")
        state = inspect()
        require(state.get("Status") == "exited" and state.get("ExitCode") == 0
                and state.get("OOMKilled") is False and state.get("Pid") == 0, "unclean probe exit")
        require(policy() == p and PROBE.read_text() == script, "policy/probe drift")
    finally:
        docker("rm", "--force", ident, seconds=p["outer_kill_grace_seconds"])
        require(not docker("ps", "-aq", "--no-trunc", "--filter", f"id={ident}").strip()
                and not docker("ps", "-aq", "--no-trunc", "--filter", f"name=^/{name}$").strip(),
                "cleanup unconfirmed")
        pending.unlink()


def acquire_lock(lock):
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        raise Denied("another Build preflight is active") from None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("node_distribution", type=Path,
                        help="operator-controlled disposable copy of the pinned trial distribution")
    args = parser.parse_args()
    p, script = policy(), PROBE.read_text()
    tool = args.node_distribution.resolve(strict=True)
    require(tool.is_dir() and tool.parent == Path("/tmp") and tool.stat().st_uid == os.getuid()
            and re.fullmatch(r"autofactum-build-tool-fixture[.][a-zA-Z0-9]+", tool.name),
            "requires an operator-owned disposable Node copy under /tmp")
    require(os.getuid() != 0 and p["concurrency"] == 1, "requires one non-root operator")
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
        scratch = Path(tmp)
        inputs = {"/tool": tool, "/source": scratch / "source", "/cache": scratch / "cache"}
        for guest in ("/source", "/cache"):
            inputs[guest].mkdir(mode=0o755)
            (inputs[guest] / "fixture").write_text(guest[1:] + "\n")
        run_probe(docker, root.name, root / "pending", inputs, script, p)
    print("Build v1 disposable control probe passed; Build and Browser remain unavailable")


if __name__ == "__main__":
    try:
        main()
    except (Denied, OSError, ValueError, KeyError, TypeError) as error:
        print("preflight denied: " + (str(error) if isinstance(error, Denied)
                                     else type(error).__name__), file=sys.stderr)
        sys.exit(1)
