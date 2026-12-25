"""Offline negative fixtures for the Build v1 enforcement-only probe."""
import base64
import copy
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

M = runpy.run_path(str(Path(__file__).with_name("preflight-build.py")))
POLICY = M["policy"]()
SCRIPT = M["probe_script"](False)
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


def dist_entry(name, data):
    return f"{len(data)} {hashlib.sha256(data).hexdigest()} {name}\n".encode() + data


def dist_stream(*entries):
    return M["DIST_HEADER"] + b"".join(dist_entry(*entry) for entry in entries) + M["DIST_END"]


class PreflightTest(unittest.TestCase):
    def test_screen_frame_is_bounded_and_exact(self):
        marker = b"browser-rendered-v1\n"
        png = b"\x89PNG\r\n\x1a\nfixture"
        frame = lambda raw: b"browser-png-v1 %d\n" % len(raw) + raw
        parse = M["split_browser_capture"]
        self.assertEqual(parse(marker + frame(png)), (marker, png))
        for bad in (marker, frame(png), marker + frame(b"other"), marker + frame(png)[:-1],
                    marker + frame(png) + b"extra", marker + frame(png + bytes(M["SCREENSHOT_LIMIT"])),
                    marker + b"browser-png-v1 0008\n" + png[:8]):
            with self.assertRaises(M["Denied"]):
                parse(bad)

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

    def test_snapshot_is_exact_and_excludes_git_and_install_state(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            M["snapshot"](root)
            lock = root / "package-lock.json"
            self.assertEqual(hashlib.sha256(lock.read_bytes()).hexdigest(),
                             POLICY["trial_lockfile_sha256"])
            self.assertEqual(sum(p.is_file() for p in root.rglob("*")), 24)
            self.assertRegex(M["archive_digest"](root), r"^[a-f0-9]{64}$")
            for name in (".git", "node_modules", "dist"):
                self.assertFalse((root / name).exists())

    def test_cache_only_contains_verified_lockfile_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            seed, dest = Path(tmp) / "seed", Path(tmp) / "dest"
            seed.mkdir()
            dest.mkdir()

            def entry(data):
                digest = hashlib.sha512(data).digest()
                h = digest.hex()
                return ("sha512-" + base64.b64encode(digest).decode(),
                        Path("content-v2", "sha512", h[:2], h[2:4], h[4:]))

            good, rel = entry(b"test dependency")
            optional, _ = entry(b"unused platform dependency")
            lock = json.dumps({"packages": {"": {}, "node_modules/test": {"integrity": good},
                "node_modules/optional": {"integrity": optional, "optional": True}}}).encode()
            p = {**POLICY, "trial_lockfile_sha256": hashlib.sha256(lock).hexdigest()}
            copy_cache = M["scoped_cache"]
            (seed / "registry-auth-not-for-the-container").write_text("synthetic secret")
            with self.assertRaisesRegex(M["Denied"], "lockfile drift"):
                copy_cache(lock + b" ", seed, dest, p)
            with self.assertRaisesRegex(M["Denied"], "required offline dependency missing"):
                copy_cache(lock, seed, dest, p)
            origin = seed / rel
            origin.parent.mkdir(parents=True)
            origin.write_bytes(b"corrupt")
            with self.assertRaisesRegex(M["Denied"], "offline dependency digest mismatch"):
                copy_cache(lock, seed, dest, p)
            origin.unlink()
            origin.symlink_to(seed / "registry-auth-not-for-the-container")
            with self.assertRaisesRegex(M["Denied"], "unsafe cache path"):
                copy_cache(lock, seed, dest, p)
            origin.unlink()
            origin.write_bytes(b"test dependency")
            copy_cache(lock, seed, dest, p)
            self.assertEqual([f.relative_to(dest) for f in dest.rglob("*") if f.is_file()], [rel])
            self.assertEqual((dest / rel).read_bytes(), b"test dependency")

    def test_dist_stream_bounds_and_paths(self):
        valid = dist_stream(("assets/a.js", b"script"), ("index.html", b"<html>"))
        self.assertEqual(M["decode_dist"](valid + b"tail"),
                         ({"assets/a.js": b"script", "index.html": b"<html>"}, b"tail"))
        for name in ("/absolute", "../escape", "sub/../escape", "a//b", ".git/a",
                     "node_modules/a", "a\\escape", "a b", "x" * 193, "x/" * 8 + "a"):
            with self.subTest(name=name), self.assertRaises(M["Denied"]):
                M["decode_dist"](dist_stream((name, b"x"), ("index.html", b"x")))
        for stream in (
            valid.removesuffix(M["DIST_END"]), valid.replace(b"script", b"tamper"),
            dist_stream(("index.html", b"")),
            dist_stream(("index.html", b"html"), ("index.html", b"other")),
            dist_stream(("index.html", b"html"), ("index.html/a", b"x")),
            dist_stream(("index.html", b"html"), ("assets/a.js", b"x")),
            dist_stream(("assets/x", b"X" * (1024 * 1024 + 1)), ("index.html", b"x")),
            dist_stream(("assets/x", b"X" * 1024 * 1024), ("index.html", b"X" * 1024 * 1024)),
            dist_stream(*[(f"a{i:03}", b"x") for i in range(128)], ("index.html", b"x")),
        ):
            with self.assertRaises(M["Denied"]):
                M["decode_dist"](stream)

    def test_dist_manifest_binds_provenance_and_copy_is_disposable(self):
        files = {"assets/main.js": b"script", "index.html": b"<html>"}
        manifest = M["artifact_manifest"](files, POLICY, {"CACHE_HASH": "cache"}, "probe")
        self.assertEqual(manifest, M["artifact_manifest"](
            dict(reversed(list(files.items()))), POLICY, {"CACHE_HASH": "cache"}, "probe"))
        for trial, script in (({"CACHE_HASH": "drift"}, "probe"), ({"CACHE_HASH": "cache"}, "drift")):
            self.assertNotEqual(manifest, M["artifact_manifest"](files, POLICY, trial, script))
        for case in ("ok", "consumer_error", "bytes", "missing", "symlink", "hardlink", "fifo",
                     "extra", "manifest", "directory", "mode"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                scratch = Path(tmp)

                def consume():
                    with M["browser_input"](scratch, files, manifest) as (dist, sha):
                        self.assertEqual(sha, hashlib.sha256(manifest).hexdigest())
                        self.assertEqual((dist / "assets/main.js").read_bytes(), b"script")
                        file = dist / "index.html"
                        if case == "consumer_error":
                            raise RuntimeError("simulated browser failure")
                        if case in ("bytes", "mode"):
                            file.chmod(0o644)
                        if case == "bytes":
                            file.write_bytes(b"tamper")
                            file.chmod(0o444)
                        if case in ("missing", "symlink", "hardlink", "fifo", "extra"):
                            dist.chmod(0o755)
                            if case != "extra":
                                file.unlink()
                            if case == "symlink":
                                file.symlink_to(dist / "assets/main.js")
                            elif case == "hardlink":
                                file.hardlink_to(dist / "assets/main.js")
                            elif case == "fifo":
                                os.mkfifo(file)
                            elif case == "extra":
                                (dist / "unexpected").touch()
                            dist.chmod(0o555)
                        if case == "manifest":
                            manifest_path = dist.parent / "manifest.json"
                            manifest_path.chmod(0o644)
                            manifest_path.write_bytes(manifest.replace(b'"cache"', b'"other"'))
                            manifest_path.chmod(0o444)
                        if case == "directory":
                            (dist / "assets").chmod(0o755)

                if case == "ok":
                    consume()
                else:
                    with self.assertRaises((M["Denied"], RuntimeError, OSError)):
                        consume()
                self.assertEqual(list(scratch.iterdir()), [])

    def test_browser_only_pinned_seccomp(self):
        options = M["security_options"]
        self.assertEqual(options(POLICY), ["no-new-privileges"])
        browser = M["BROWSER_TRIAL"]
        self.assertEqual(len(options(browser)), 2)
        profile = json.loads(options(browser)[1].removeprefix("seccomp="))
        self.assertEqual(profile["defaultAction"], "SCMP_ACT_ERRNO")
        with patch.object(Path, "read_bytes", return_value=b"{}"):
            with self.assertRaisesRegex(M["Denied"], "policy drift"):
                options(browser)

    def test_browser_consumes_exact_snapshot_and_requires_readiness_and_cleanup(self):
        browser = M["BROWSER_TRIAL"]
        files = {"assets/main.js": b"script", "index.html": b"<html>"}
        manifest = M["artifact_manifest"](files, POLICY, {}, "probe")
        rendered = b"memory_peak=100000000 pids_peak=42\nChrome/145.0.0.0\nbrowser-rendered-v1\n"
        for case in ("ok", "namespace", "missing_attestation", "attach_error", "oom", "drift", "leftover",
                     "wrong_network"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                pending = root / "pending"
                calls = []

                def consume():
                    with M["browser_input"](root, files, manifest) as (dist, sha):
                        inputs = {"/dist": dist}

                        def docker(verb, *args, **kwargs):
                            calls.append(verb)
                            if verb == "ps":
                                return b"leftover" if case == "leftover" and "rm" in calls else b""
                            if verb == "create":
                                nonlocal create
                                create = args
                                self.assertIn(f"BUILD_MANIFEST_SHA256={sha}", args)
                                self.assertIn("BUILD_MANIFEST=" + manifest.decode(), args)
                                self.assertEqual([arg for arg in args if arg.startswith("type=bind,")],
                                    [f"type=bind,source={dist},target=/dist,readonly,bind-recursive=disabled"])
                                self.assertNotIn("--no-sandbox", " ".join(args))
                                self.assertIn("--remote-debugging-pipe", " ".join(args))
                                return IDENT.encode()
                            if verb == "inspect":
                                controls = M["expected"](browser, inputs)
                                if case == "wrong_network":
                                    controls["NetworkMode"] = "bridge"
                                started = "start" in calls
                                return json.dumps([{
                                    "Id": IDENT, "Image": browser["image_id"],
                                    "HostConfig": controls,
                                    "Config": {"User": browser["user"], "Entrypoint": ["/usr/bin/env"],
                                               "Cmd": create[create.index(browser["image_id"]) + 1:]},
                                    "Mounts": [{"Destination": "/dist", "Source": str(dist), "Type": "bind",
                                                "RW": False, "Propagation": "rprivate"}],
                                    "State": {"Status": "exited" if started else "created",
                                              "ExitCode": 0, "OOMKilled": case == "oom", "Pid": 0},
                                }]).encode()
                            if verb == "start":
                                self.assertEqual(kwargs, {"seconds": 72, "limit": 4096})
                                if case == "namespace":
                                    return b"browser-namespace-unavailable\n"
                                if case == "attach_error":
                                    raise M["Denied"]("command timed out")
                                if case == "missing_attestation":
                                    return rendered.removesuffix(b"browser-rendered-v1\n")
                                if case == "drift":
                                    (dist / "index.html").chmod(0o644)
                                return rendered
                            if verb == "rm":
                                self.assertEqual(args, ("--force", IDENT))
                                self.assertTrue(dist.is_dir())
                                return b""
                            self.fail(f"unexpected docker verb {verb}")

                        create = ()
                        result = M["run_browser"](docker, "fixture", pending, dist, manifest)
                        self.assertEqual(result[:3], (100000000, 42, "Chrome/145.0.0.0"))

                if case == "ok":
                    consume()
                else:
                    with self.assertRaisesRegex(M["Denied"], {
                        "namespace": "readiness rejected", "attach_error": "timed out",
                        "missing_attestation": "rendered Browser probe failed", "oom": "unclean probe exit",
                        "drift": "artifact file metadata drift", "leftover": "cleanup unconfirmed",
                        "wrong_network": "NetworkMode",
                    }[case]):
                        consume()
                self.assertEqual("start" in calls, case != "wrong_network")
                self.assertEqual(calls.count("rm"), 1)
                self.assertEqual(list(root.iterdir()), [pending] if case == "leftover" else [])

    def test_frontend_trial_requires_metrics_and_confirmed_cleanup(self):
        script = M["probe_script"](True)
        trial = {"SOURCE_HASH": "1" * 64, "CACHE_HASH": "2" * 64,
                 "LOCK_HASH": POLICY["trial_lockfile_sha256"],
                 "CAPTURE_BYTES": POLICY["trial_capture_limit_bytes"]}
        base_trial = trial
        expected = b"memory_peak=571129856 pids_peak=45 cpu_throttled=34\n" + M["MARKER"]
        for case in ("ok", "marker_only", "too_many_tasks", "failed_step", "leftover",
                     "artifact_ok", "artifact_wrong_digest", "artifact_leftover", "artifact_no_marker"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                pending = Path(tmp) / "pending"
                calls = []
                export = case.startswith("artifact_")
                trial = base_trial | (M["ARTIFACT_LIMITS"] if export else {})
                retained = case.endswith("leftover")

                def docker(verb, *args, **kwargs):
                    calls.append(verb)
                    if verb == "ps":
                        return b"leftover" if retained and "rm" in calls else b""
                    if verb == "create":
                        self.assertIn("SOURCE_HASH=" + trial["SOURCE_HASH"], args)
                        self.assertIn("CACHE_HASH=" + trial["CACHE_HASH"], args)
                        return IDENT.encode()
                    if verb == "inspect":
                        i = docker_info(M["create_args"](POLICY, "fixture", INPUTS, script, trial))
                        i["State"] = {"Status": "exited" if "start" in calls else "created",
                                      "ExitCode": 0, "OOMKilled": False, "Pid": 0}
                        return json.dumps([i]).encode()
                    if verb == "start":
                        if case == "failed_step":
                            raise M["Denied"]("command failed")
                        if case == "marker_only":
                            return M["MARKER"]
                        if case == "too_many_tasks":
                            return expected.replace(b"pids_peak=45", b"pids_peak=97")
                        if export:
                            payload = dist_stream(("index.html", b"<html>"))
                            if case == "artifact_wrong_digest":
                                payload = payload.replace(b"<html>", b"<fake>")
                            return payload + (expected if case != "artifact_no_marker" else b"")
                        return expected
                    return b""

                def run():
                    return M["run_probe"](docker, "fixture", pending, INPUTS, script, POLICY, trial)
                if case == "ok":
                    self.assertEqual(run()[:3], (571129856, 45, 34))
                elif case == "artifact_ok":
                    metrics, files = run()
                    self.assertEqual(metrics[:3], (571129856, 45, 34))
                    self.assertEqual(files, {"index.html": b"<html>"})
                else:
                    with self.assertRaises(M["Denied"]):
                        run()
                self.assertIn("rm", calls)
                self.assertEqual(pending.exists(), retained)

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

    def test_native_cpu_list_is_bounded_and_canonical(self):
        cpu_list = M["native_cpu_list"]
        self.assertEqual(cpu_list({9, 6, 8, 2}), "2,6")
        self.assertEqual(cpu_list({9, 6, 7}), "6-7")
        self.assertEqual(cpu_list({9}), "9")
        with self.assertRaisesRegex(M["Denied"], "affinity unavailable"):
            cpu_list(set())

    def test_native_diagnostics_fail_closed(self):
        result = M["native_browser_result"]
        for marker, message in (
            ("native-cgroup-unavailable", "missing effective cgroup"),
            ("native-affinity-mismatch", "effective CPU affinity mismatch"),
            ("native-pids-events-invalid", "invalid pids.events telemetry"),
            ("native-pids-exhausted", "pids controller rejected a task"),
            ("native-driver-timeout", "driver watchdog expired"),
            ("native-driver-failed", "driver did not complete successfully"),
        ):
            with self.subTest(marker=marker), self.assertRaisesRegex(M["Denied"], message):
                result((marker + "\n").encode(), 1, "fixture")
        rendered = b"memory_peak=100000000 pids_peak=42\nChrome/145.0.0.0\nbrowser-rendered-v1\n"
        self.assertEqual(result(rendered, 1, "fixture"),
                         (100000000, 42, "Chrome/145.0.0.0", 1, "fixture"))
        with self.assertRaisesRegex(M["Denied"], "rendered Browser probe failed"):
            result(rendered + b"native-pids-exhausted\n", 1, "fixture")

    def test_native_probe_affinity_and_pid_events(self):
        # Execute the actual Bash checks without requiring a service or namespace.
        checks = M["NATIVE_PROBE"].read_text().split('ulimit -Sv "$AS_KIB"', 1)[0]
        key = "Cpus_allowed_list:"
        affinity = next(line.split()[1] for line in Path("/proc/self/status").read_text().splitlines()
                        if line.startswith(key))
        for expected, events, result in (
            (affinity, "max 0\n", b"pass\n"),
            ("invalid", "max 0\n", b"native-affinity-mismatch\n"),
            (affinity, "max 3\n", b"native-pids-exhausted\n"),
            (affinity, "max bad\n", b"native-pids-events-invalid\n"),
            (affinity, "unknown 0\n", b"native-pids-events-invalid\n"),
        ):
            with self.subTest(affinity=expected, events=events), tempfile.TemporaryDirectory() as tmp:
                fixture = Path(tmp) / "pids.events"
                fixture.write_text(events)
                output = subprocess.check_output((
                    "/bin/bash", "-euc",
                    checks + '\nNATIVE_CPU_LIST=$1; native_affinity; native_pid_events "$2"; echo pass',
                    "fixture", expected, str(fixture),
                ), timeout=5)
                self.assertEqual(output, result)

    def test_native_service_cleanup_and_no_fallback(self):
        unit = "fixture.service"
        def run(case, tmp):
            pending = Path(tmp) / "native-pending"
            active = False
            manager = "--system" if case == "system_denied" else "--user"
            launches = []
            if case == "pending":
                pending.touch()
            def fake_command(argv, seconds, limit, env):
                nonlocal active
                if "/usr/bin/systemctl" == argv[0]:
                    self.assertIn(manager, argv)
                    if "stop" in argv:
                        if case == "cleanup":
                            raise M["Denied"]("cleanup failed")
                        active = False
                    if "show" in argv:
                        return b"loaded\n" if active else b"not-found\n"
                    return b""
                self.assertEqual(argv[0], "/usr/bin/systemd-run")
                self.assertIn(manager, argv)
                self.assertIn("--no-ask-password", argv)
                if manager == "--system":
                    self.assertIn(f"--uid={os.getuid()}", argv)
                    self.assertIn(f"--gid={os.getgid()}", argv)
                self.assertIn("KillMode=control-group", argv)
                for setting in ("MemorySwapMax=0", "CPUAffinity=2,6", "CPUQuota=200%",
                                "CPUQuotaPeriodSec=100000us", "TasksMax=192", "RuntimeMaxSec=60",
                                "NoNewPrivileges=yes"):
                    self.assertIn(setting, argv)
                self.assertEqual((seconds, limit), (72, 4096))
                launches.append(argv)
                active = case in ("timeout", "cleanup")
                if case in ("timeout", "cleanup", "manager_denied", "system_denied"):
                    raise M["Denied"](case)
                return b"synthetic result"
            real_exists = Path.exists
            def exists(path):
                return active if str(path).startswith("/sys/fs/cgroup/") else real_exists(path)
            fn = M["native_service"]
            with patch.dict(fn.__globals__, {"command": fake_command}), patch.object(Path, "exists", exists):
                if case == "ok":
                    self.assertEqual(fn(unit, pending, ("/fixture",), {}, cpu_list="2,6")[0], b"synthetic result")
                else:
                    with self.assertRaises(M["Denied"]):
                        fn(unit, pending, ("/fixture",), {}, cpu_list="2,6",
                           system_manager=manager == "--system")
                self.assertEqual(len(launches), int(case != "pending"))
                self.assertEqual(active, case == "cleanup")
                self.assertEqual(pending.exists(), case in ("cleanup", "pending"))

        for case in ("ok", "timeout", "cleanup", "pending", "manager_denied", "system_denied"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                run(case, tmp)

    def test_native_toolchain_content_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            node = Path(tmp) / "node"
            chrome = Path(tmp) / "chromium-1248"
            node.write_bytes(b"node")
            chrome.mkdir()
            item = chrome / "file"
            item.write_bytes(b"browser")
            fn = M["check_native_tools"]
            node_hash = hashlib.sha256(node.read_bytes()).hexdigest()
            with patch.dict(fn.__globals__, {"NATIVE_CHROMIUM": M["archive_digest"](chrome)}):
                fn(node, chrome, node_hash)
                with self.assertRaisesRegex(M["Denied"], "Node binary drift"):
                    fn(node, chrome, "0" * 64)
                item.write_bytes(b"altered browser")
                with self.assertRaisesRegex(M["Denied"], "Chromium distribution drift"):
                    fn(node, chrome, node_hash)


if __name__ == "__main__":
    unittest.main()
