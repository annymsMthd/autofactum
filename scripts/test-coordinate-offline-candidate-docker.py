#!/usr/bin/env python3
"""Daemon-free coordinator state machine regression tests."""

import pathlib
import runpy
import subprocess
import tempfile
import types
import unittest

C = runpy.run_path(str(pathlib.Path(__file__).with_name("coordinate-offline-candidate-docker.py")))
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
