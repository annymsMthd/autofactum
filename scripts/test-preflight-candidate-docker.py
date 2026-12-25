"""Local adapter regressions; Docker is exercised by the ignored Rust staging test."""
from contextlib import contextmanager
from pathlib import Path
import runpy
import socket
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

ENTRY = Path(__file__).with_name("preflight-candidate-docker.py").resolve()
M = runpy.run_path(str(ENTRY))
O = runpy.run_path(str(ENTRY.with_name("run-offline-candidate-docker.py")))
P = M["P"]
Denied = M["Denied"]


class AdapterTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.published = root / "published"
        self.published.mkdir(mode=0o700)
        self.path = self.published / "receipt.json"
        self.repo = root / "repo"
        self.repo.mkdir()
        self.git("init", "-q")
        self.git("fetch", "-q", "--no-tags", str(ENTRY.parent.parent), P["TRIAL_COMMIT"])
        self.git("checkout", "-q", P["TRIAL_COMMIT"])
        self.git("update-ref", M["BASE"], P["TRIAL_COMMIT"])
        self.file = self.repo / "frontend/src/preflight-fixture.ts"
        self.file.write_text("export const fixture = true;\n")
        self.receipt = {"version": 1, "tree_sha": self.stage(), "identity": {
            "run_id": "00000000-0000-0000-0000-000000000000", "node_id": "implementation",
            "repository": "fixture/repo", "base_sha": P["TRIAL_COMMIT"], "batch_sha256": "a" * 64}}
        self.pin = self.write_receipt()

    def git(self, *args):
        return subprocess.check_output(["/usr/bin/git", "-C", str(self.repo), *args])

    def stage(self):
        self.git("add", ".")
        tree = self.git("write-tree").strip().decode()
        self.git("update-ref", M["CANDIDATE"], tree)
        return tree

    def write_receipt(self):
        data = M["canonical"](self.receipt)
        self.path.write_bytes(data)
        return P["digest"](data)

    def test_receipt_requires_exact_pin_safe_file_and_supported_schema(self):
        self.assertEqual(M["read_receipt"](self.path, self.pin), self.receipt)
        self.receipt["identity"]["batch_sha256"] = "b" * 64
        changed_pin = self.write_receipt()
        with self.assertRaisesRegex(Denied, "receipt pin mismatch"):
            M["read_receipt"](self.path, self.pin)
        target = self.path.with_name("other")
        self.path.rename(target)
        self.path.symlink_to(target)
        with self.assertRaises(OSError):
            M["read_receipt"](self.path, changed_pin)
        self.path.unlink()
        self.receipt["command"] = "untrusted"
        with self.assertRaisesRegex(Denied, "unsupported candidate receipt"):
            M["read_receipt"](self.path, self.write_receipt())

    def test_candidate_is_git_snapshot_not_worktree_and_ref_drift_denied(self):
        subtree = M["candidate_source"](self.git, self.receipt)
        self.file.write_text("worktree drift\n")
        dest = self.published / "snapshot"
        dest.mkdir()
        P["snapshot_tree"](dest, self.git, subtree)
        self.assertEqual((dest / "src" / self.file.name).read_text(), "export const fixture = true;\n")
        self.stage()
        with self.assertRaisesRegex(Denied, "candidate ref drift"):
            M["candidate_source"](self.git, self.receipt)

    def test_non_frontend_and_package_drift_denied(self):
        outer = self.repo / "outside.txt"
        outer.write_text("not covered\n")
        self.receipt["tree_sha"] = self.stage()
        with self.assertRaisesRegex(Denied, "only frontend"):
            M["candidate_source"](self.git, self.receipt)
        outer.unlink()
        package = self.repo / "frontend/package.json"
        package.write_text('{"scripts":{"build":"true"}}\n')
        self.receipt["tree_sha"] = self.stage()
        with self.assertRaisesRegex(Denied, "package command drift"):
            M["candidate_source"](self.git, self.receipt)

    def test_unsafe_snapshot_entry_denied(self):
        self.file.unlink()
        self.file.symlink_to("/var/run/docker.sock")
        self.receipt["tree_sha"] = self.stage()
        subtree = M["candidate_source"](self.git, self.receipt)
        with self.assertRaisesRegex(Denied, "unsupported frontend entry"):
            P["snapshot_tree"](self.published / "snapshot", self.git, subtree)

    def test_profile_pin_is_exact_and_rejected_before_receipt_or_docker(self):
        policy, script = P["policy"](), P["probe_script"](True)
        build = M["profile"]("build", policy, script)
        browser = M["profile"]("browser", policy, script)
        self.assertNotEqual(build["policySha256"], browser["policySha256"])
        self.assertNotEqual(build, M["profile"]("build", policy, script + "\n"))
        with patch.dict(P, preflight_slot=lambda: self.fail("unexpected Docker setup")):
            args = SimpleNamespace(profile="browser", profile_sha256=build["policySha256"])
            with self.assertRaisesRegex(Denied, "profile pin mismatch"):
                M["execute"](args)

    def test_build_denial_never_runs_browser_or_returns_evidence(self):
        (self.repo / ".git").rename(self.published / "git")
        selected = M["profile"]("browser", P["policy"](), P["probe_script"](True))
        args = SimpleNamespace(profile="browser", profile_sha256=selected["policySha256"],
                               receipt=self.path, receipt_sha256=self.pin,
                               node_distribution=Path("/unused"), cache_seed=Path("/unused"))
        run_browser = Mock()
        run_build = Mock(side_effect=Denied("simulated Docker denial"))

        @contextmanager
        def slot():
            with tempfile.TemporaryDirectory() as tmp:
                yield Mock(), self.published, Path(tmp)

        with patch.dict(P, pinned_tool=Mock(return_value=Path("/unused")),
                        scoped_cache=Mock(), run_probe=run_build, run_browser=run_browser,
                        preflight_slot=slot), patch.dict(M["execute"].__globals__, verify_tool=Mock()):
            with self.assertRaisesRegex(Denied, "simulated Docker denial"):
                M["execute"](args)
        run_build.assert_called_once()
        run_browser.assert_not_called()
        inputs = run_build.call_args.args[3]
        self.assertEqual(set(inputs), {"/source", "/cache", "/tool"})

    def test_node_distribution_socket_and_wrong_digest_denied_before_bind(self):
        tool = self.published / "tool"
        tool.mkdir()
        (tool / "node").write_bytes(b"fixture")
        rejected = {"node_distribution_tar_sha256": "a" * 64}
        with self.assertRaisesRegex(Denied, "Node distribution drift"):
            M["verify_tool"](tool, rejected)
        with socket.socket(socket.AF_UNIX) as endpoint:
            endpoint.bind(str(tool / "sock"))
            with self.assertRaisesRegex(Denied, "unsafe tool entry"):
                M["verify_tool"](tool, rejected)

    def handoff(self):
        slot = self.published.parent / "slot"
        slot.mkdir(mode=0o700)
        request = {"version": 1, "grantId": "00000000-0000-0000-0000-000000000001",
                   "blueprintSha256": "a" * 64, "testNode": "test",
                   "candidate": self.receipt, "receiptSha256": self.pin,
                   "frontendTree": M["candidate_source"](self.git, self.receipt),
                   "profile": M["profile"]("build", P["policy"](), P["probe_script"](True))}
        O["install"](slot, "request.json", request)
        O["install"](slot, "grant.json", request)
        args = SimpleNamespace(slot=slot, receipt=self.path,
                               node_distribution=Path("/unused"), cache_seed=Path("/unused"))
        return args, request

    def test_offline_operator_requires_private_current_matching_grant(self):
        args, request = self.handoff()
        execute = Mock()
        grant = args.slot / "grant.json"
        grant.chmod(0o644)
        with self.assertRaisesRegex(O["Denied"], "unsafe handoff file"):
            O["dispatch"](args, execute)
        grant.unlink()
        O["install"](args.slot, "grant.json", dict(request, testNode="another-test"))
        with self.assertRaisesRegex(O["Denied"], "authorization changed"):
            O["dispatch"](args, execute)
        execute.assert_not_called()
        self.assertFalse((args.slot / "claimed.json").exists())

    def test_offline_operator_claim_prevents_retry_and_failure_is_private(self):
        args, request = self.handoff()
        failure = Mock(side_effect=O["Denied"]("simulated failure including undisclosed detail"))
        with self.assertRaises(O["Denied"]):
            O["dispatch"](args, failure)
        self.assertEqual(O["read"](args.slot, "result.json"),
                         {"status": "failed", "request": request})
        with self.assertRaisesRegex(O["Denied"], "already resolved"):
            O["dispatch"](args, failure)
        (args.slot / "result.json").unlink()
        with self.assertRaises(FileExistsError):
            O["dispatch"](args, failure)
        failure.assert_called_once()

    def test_offline_operator_rechecks_revocation_before_writing_success(self):
        args, request = self.handoff()

        def revoke(_args, authorize, expected):
            self.assertEqual(expected["candidate"], request["candidate"])
            authorize()
            (args.slot / "grant.json").unlink()
            return {"unexpected": "must not be published"}

        with self.assertRaises(FileNotFoundError):
            O["dispatch"](args, revoke)
        self.assertTrue((args.slot / "claimed.json").exists())
        self.assertFalse((args.slot / "result.json").exists())

    def test_cli_has_no_command_image_mount_or_native_switch(self):
        base = [sys.executable, str(ENTRY), "run", "build", "--receipt", str(self.path),
                "--node-distribution", "/unused", "--cache-seed", "/unused",
                "--receipt-sha256", self.pin, "--profile-sha256", "bad"]
        for flag in ("--image", "--command", "--mount", "--render-browser-native"):
            with self.subTest(flag=flag):
                run = subprocess.run([*base, flag, "override"], capture_output=True)
                self.assertEqual(run.returncode, 2)
                self.assertEqual(run.stdout, b"")
        run = subprocess.run(base, capture_output=True)
        self.assertEqual(run.returncode, 1)
        self.assertEqual(run.stdout, b"")
        self.assertIn(b"profile pin mismatch", run.stderr)


if __name__ == "__main__":
    unittest.main()
