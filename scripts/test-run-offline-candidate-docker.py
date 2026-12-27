#!/usr/bin/env python3
"""Readiness receipt regression tests for the offline mixed coordinator."""
import json, pathlib, runpy, tempfile, types, unittest
from unittest.mock import patch
from uuid import uuid4

R = runpy.run_path(str(pathlib.Path(__file__).with_name("run-offline-candidate-docker.py")))

class Readiness(unittest.TestCase):
    def args(self, root):
        return types.SimpleNamespace(
            readiness=root/"ready.json", trusted_checkout=root/"trusted",
            run_id=str(uuid4()), grant_id=str(uuid4()))

    def test_receipt_requires_successful_real_preflight_and_binds_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=pathlib.Path(tmp); root.chmod(0o700); args=self.args(root)
            calls=[]
            def preflight(trusted, require): calls.append(trusted); return ({}, {})
            with patch.dict(R["MIXED"], preflight=preflight, assets_sha256=lambda:"a"*64):
                R["write_readiness"](args)
            self.assertEqual(calls,[args.trusted_checkout])
            self.assertEqual(json.loads(args.readiness.read_text()), {
                "version":1,"runId":args.run_id,"grantId":args.grant_id,
                "assetsSha256":"a"*64})
            self.assertEqual(args.readiness.stat().st_mode & 0o777,0o600)

    def test_failed_preflight_writes_no_receipt(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=pathlib.Path(tmp); root.chmod(0o700); args=self.args(root)
            def denied(*_): raise R["Denied"]("assets unavailable")
            with patch.dict(R["MIXED"], preflight=denied):
                with self.assertRaises(R["Denied"]): R["write_readiness"](args)
            self.assertFalse(args.readiness.exists())

if __name__ == "__main__": unittest.main()
