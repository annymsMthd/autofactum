#!/usr/bin/env python3
"""Daemon-free coordinator state machine regression tests."""

import pathlib
import runpy
import subprocess
import tempfile
import types
import unittest

AUTO = runpy.run_path(str(pathlib.Path(__file__).with_name("auto-dispatch-docker-review.py")))
C = AUTO["COORDINATOR"]
PASSED = C["PASSED"]
CLAIMED = C["CLAIMED"]
AWAITING = b"isolated-docker-v1 awaiting " + b"0" * 64 + b"\n"


class Coordinator(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        slot = pathlib.Path(tmp.name)
        self.args = types.SimpleNamespace(
            slot=slot, candidate_root=slot, run="run", grant="grant", profile="build",
            node_distribution=slot, cache_seed=slot,
        )
        self.calls = []

    def run_adapter(self, argv, timeout, limit, env):
        self.calls.append(argv)
        self.assertGreater(timeout, 0)
        self.assertLess(timeout, 400)
        self.assertNotIn("DATABASE_URL", env)

    def coordinate(self, *states, adapter=None):
        state = iter(states)
        C["coordinate"](self.args, lambda _: next(state), adapter or self.run_adapter)

    def test_only_exact_durable_pass_is_success(self):
        for invalid in (b"", b"awaiting operator\n", CLAIMED, PASSED + b"extra"):
            with self.assertRaises(C["Denied"]):
                self.coordinate(invalid)
        self.coordinate(PASSED)
        self.assertEqual(self.calls, [])
        self.coordinate(AWAITING, PASSED)
        self.assertEqual(len(self.calls), 1)

    def test_zero_exit_without_result_and_restart(self):
        with self.assertRaisesRegex(C["Denied"], "no verified durable pass"):
            self.coordinate(AWAITING, CLAIMED)
        with self.assertRaisesRegex(C["Denied"], "previous dispatch"):
            self.coordinate(AWAITING)
        self.assertEqual(len(self.calls), 1)
        self.coordinate(PASSED)
        self.assertEqual(len(self.calls), 1)

    def test_adapter_timeout_before_claim_never_retries(self):
        def timed_out(*args):
            self.run_adapter(*args)
            raise C["Denied"]("command timed out")

        with self.assertRaisesRegex(C["Denied"], "did not complete cleanly"):
            self.coordinate(AWAITING, AWAITING, adapter=timed_out)
        with self.assertRaisesRegex(C["Denied"], "previous dispatch"):
            self.coordinate(AWAITING)
        self.assertEqual(len(self.calls), 1)

    def auto(self, *states, wait=4, adapter=None):
        self.args.docker_review = True
        self.args.describe = False
        self.args.profile = "browser-evidence"
        self.args.wait_seconds = wait
        tick = 0
        states = iter(states)

        def worker(_):
            state = next(states)
            if isinstance(state, Exception):
                raise state
            return state

        def sleep(seconds):
            nonlocal tick
            tick += seconds

        AUTO["auto_dispatch"](self.args, worker, adapter or self.run_adapter,
                           now=lambda: tick, sleep=sleep)

    def test_auto_waits_for_exact_worker_admission(self):
        denied = C["Denied"]("grant absent")
        with self.assertRaisesRegex(C["Denied"], "did not become eligible"):
            self.auto(denied, denied, denied)
        self.assertEqual(self.calls, [])
        self.assertFalse((self.args.slot / C["DISPATCH_RECORD"]).exists())
        self.auto(denied, AWAITING, AWAITING, PASSED)
        self.assertEqual(len(self.calls), 1)
        self.auto(PASSED, wait=0)
        self.assertEqual(len(self.calls), 1)

    def test_revoked_between_readiness_and_dispatch_is_not_retried(self):
        with self.assertRaisesRegex(C["Denied"], "grant revoked"):
            self.auto(AWAITING, C["Denied"]("grant revoked"))
        self.assertEqual(self.calls, [])
        self.assertFalse((self.args.slot / C["DISPATCH_RECORD"]).exists())

    def test_automatic_restart_does_not_retry_uncertain_dispatch(self):
        def interrupted(*args):
            self.run_adapter(*args)
            raise C["Denied"]("adapter interrupted before claim")

        with self.assertRaisesRegex(C["Denied"], "did not complete cleanly"):
            self.auto(AWAITING, AWAITING, AWAITING, adapter=interrupted)
        for status in (AWAITING, CLAIMED, C["Denied"]("grant revoked")):
            with self.assertRaisesRegex(C["Denied"], "not redispatched"):
                self.auto(status)
        self.auto(PASSED)
        self.assertEqual(len(self.calls), 1)

    def test_worker_socket_guard_survives_exec(self):
        probe = ("import socket, errno;"
                 "socket.socket(socket.AF_INET).close();"
                 "\ntry: socket.socket(socket.AF_UNIX)"
                 "\nexcept OSError as e: assert e.errno == errno.EACCES"
                 "\nelse: raise AssertionError('worker can open a Unix socket')")
        result = subprocess.run(
            ["/usr/bin/python3", "-I", "-c", C["WITHOUT_UNIX_SOCKETS"],
             "/usr/bin/python3", "-I", "-c", probe], timeout=5, check=False,
        )
        self.assertEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
