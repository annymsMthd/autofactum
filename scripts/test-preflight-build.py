"""Offline negative fixtures for the Build v1 enforcement-only probe."""
import copy
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

M = runpy.run_path(str(Path(__file__).with_name("preflight-build.py")))
POLICY = M["policy"]()
SCRIPT = M["PROBE"].read_text()
IDENT = "a" * 64
INPUTS = {path: Path("/tmp/fixture" + path) for path in ("/tool", "/source", "/cache")}


def docker_info(args):
    return {
        "Id": IDENT, "Image": POLICY["image_id"],
        "Config": {"User": POLICY["user"], "Entrypoint": ["/usr/bin/env"],
                   "Cmd": args[args.index(POLICY["image_id"]) + 1:]},
        "HostConfig": M["expected"](POLICY, INPUTS),
        "Mounts": [{"Destination": guest, "Source": str(host), "Type": "bind",
                    "RW": False, "Propagation": "rprivate"} for guest, host in INPUTS.items()],
    }


class PreflightTest(unittest.TestCase):
    def test_missing_or_wrong_inspect_controls_and_tool_invocation(self):
        args = M["create_args"](POLICY, "fixture", INPUTS, SCRIPT)
        info = docker_info(args)

        def verify(candidate):
            M["verify_container"](candidate, POLICY, IDENT, INPUTS, args)

        verify(info)
        for key, value in info["HostConfig"].items():
            for missing in (False, True):
                with self.subTest(key=key, missing=missing):
                    bad = copy.deepcopy(info)
                    if missing:
                        del bad["HostConfig"][key]
                    else:
                        bad["HostConfig"][key] = "mismatched"
                    with self.assertRaises(M["Denied"]):
                        verify(bad)
        for path, value in [("Image", "wrong"), ("Mounts", [])]:
            bad = {**info, path: value}
            with self.assertRaises(M["Denied"]):
                verify(bad)
        bad = copy.deepcopy(info)
        bad["Config"]["Cmd"][-1] = "untrusted command"
        with self.assertRaises(M["Denied"]):
            verify(bad)

    def test_effective_controller_files_not_just_docker_configuration(self):
        for target in (None, "cpu.max", "memory.max", "memory.swap.max", "pids.max"):
            for mismatch in (False, True):
                with self.subTest(target=target, mismatch=mismatch), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    for name, value in {"cpu.max": "100000 100000", "memory.max": "805306368",
                                        "memory.swap.max": "0", "pids.max": "96"}.items():
                        if name != target or mismatch:
                            (root / name).write_text(value if name != target else "max")
                    # Use production Bash checks with a synthetic cgroup filesystem.
                    defs = SCRIPT.split("\nulimit -Sv")[0].replace("/sys/fs/cgroup", tmp)
                    defs = defs.replace("/proc/self/cgroup", str(root / "membership"))
                    (root / "membership").write_text("0::/\n")
                    shell = defs + """
stat() { echo cgroup2fs; }
ulimit() {
    case "$1" in
        -Sv|-Hv) echo "$AS_KIB";; -Sf|-Hf) echo "$FSIZE_KIB";;
        -Sn|-Hn) echo "$NOFILE";; -Sc|-Hc) echo 0;;
    esac
}
limits
"""
                    env = {name: str(value) for name, value in M["settings"](POLICY).items()}
                    run = subprocess.run(["/bin/bash", "-c", shell], env=env, capture_output=True)
                    self.assertEqual(run.returncode == 0, target is None)

    def test_single_preflight_slot(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "lock"
            with path.open("a") as first, path.open("a") as second:
                M["acquire_lock"](first)
                with self.assertRaisesRegex(M["Denied"], "another Build preflight"):
                    M["acquire_lock"](second)
            with path.open("a") as next_run:
                M["acquire_lock"](next_run)

    def test_wall_and_output_caps(self):
        for code, seconds, limit, error in [
            ("import time; time.sleep(30)", 0.1, 1024, "timed out"),
            ("print('x' * 10000)", 3, 50, "output cap"),
        ]:
            with self.assertRaisesRegex(M["Denied"], error):
                M["command"]([sys.executable, "-c", code], seconds, limit, {})

    def test_cleanup_and_drift(self):
        for case in ("ok", "timeout", "output", "isolation", "drift", "after_drift", "oom", "cleanup",
                     "uncertain_create", "existing"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                pending = Path(tmp) / "pending"
                calls = []

                def docker(verb, *args, **kwargs):
                    calls.append(verb)
                    if verb == "ps":
                        return b"existing" if case == "existing" else b""
                    if verb == "create":
                        if case == "uncertain_create":
                            raise M["Denied"]("command timed out")
                        return IDENT.encode()
                    if verb == "inspect":
                        i = docker_info(M["create_args"](POLICY, "fixture", INPUTS, SCRIPT))
                        started = "start" in calls
                        i["State"] = {"Status": "exited" if started else "created", "ExitCode": 0,
                                      "OOMKilled": case == "oom", "Pid": 0}
                        if case == "isolation":
                            i["HostConfig"]["NetworkMode"] = "host"
                        return json.dumps([i]).encode()
                    if verb == "start":
                        self.assertEqual(kwargs, {"seconds": POLICY["outer_deadline_seconds"],
                                                  "limit": POLICY["trial_capture_limit_bytes"]})
                        if case in ("timeout", "output"):
                            raise M["Denied"](case)
                        return M["MARKER"]
                    if verb == "rm" and case == "cleanup":
                        raise M["Denied"]("cleanup timed out")
                    return b""

                run_probe = M["run_probe"]
                with patch.dict(run_probe.__globals__, {"policy": lambda: {} if (
                        case == "drift" or (case == "after_drift" and "start" in calls)) else POLICY}):
                    if case == "ok":
                        run_probe(docker, "fixture", pending, INPUTS, SCRIPT, POLICY)
                    else:
                        with self.assertRaises(M["Denied"]):
                            run_probe(docker, "fixture", pending, INPUTS, SCRIPT, POLICY)
                self.assertEqual("start" in calls, case not in
                                 ("isolation", "drift", "uncertain_create", "existing"))
                self.assertEqual("rm" in calls, case not in ("uncertain_create", "existing"))
                self.assertEqual(pending.exists(), case in ("cleanup", "uncertain_create"))
                if pending.exists():
                    self.assertEqual(pending.read_text(), IDENT + "\n" if case == "cleanup" else "")
                    with self.assertRaisesRegex(M["Denied"], "previous cleanup"):
                        run_probe(docker, "fixture", pending, INPUTS, SCRIPT, POLICY)


if __name__ == "__main__":
    unittest.main()
