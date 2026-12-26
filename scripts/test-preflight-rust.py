from pathlib import Path
import json, runpy, tempfile, unittest
from unittest.mock import patch
M=runpy.run_path(str(Path(__file__).with_name("preflight-rust.py")))
class RustPreflightTest(unittest.TestCase):
    def test_policy_pins_offline_locked_commands_and_limits(self):
        p=M["policy"](); self.assertEqual(p["network"],"none"); self.assertEqual(p["swap_bytes"],0)
        self.assertEqual(p["source"],"read-only exact Git archive plus credential-free complete history bundle")
        self.assertEqual(p["command"][1][1:3],["clippy","--offline"])
        self.assertIn("--locked",p["command"][1]); self.assertIn("--locked",p["command"][2])
    def test_policy_rejects_command_drift(self):
        original=json.loads(M["POLICY_PATH"].read_text())
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp)/"policy.json"; original["command"]=[["cargo","test"]]; path.write_text(json.dumps(original))
            with patch.dict(M["policy"].__globals__,POLICY_PATH=path):
                with self.assertRaisesRegex(M["Denied"],"command drift"): M["policy"]()
    def test_snapshot_is_exact_tree_and_denies_other_repository(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest=Path(tmp)/"snapshot"; dest.mkdir(); commit,tree=M["snapshot"](M["ROOT"],"HEAD",dest)
            self.assertRegex(commit,"^[a-f0-9]{40}$")
            self.assertEqual(tree,M["git"](M["ROOT"],"rev-parse","HEAD^{tree}").strip().decode())
            self.assertFalse((dest/".git").exists())
            with self.assertRaisesRegex(M["Denied"],"only this repository"): M["snapshot"](Path(tmp),"HEAD",dest)
    def test_history_bundle_is_complete_and_has_no_remote_configuration(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle=Path(tmp)/"history.bundle"
            sha=M["history_bundle"](M["ROOT"],"HEAD",bundle)
            self.assertEqual(sha,M["digest"](bundle))
            checkout=Path(tmp)/"checkout"; checkout.mkdir()
            M["subprocess"].run(["git","-C",str(checkout),"init","--quiet"],check=True)
            M["subprocess"].run(["git","-C",str(checkout),"fetch","--quiet",str(bundle),"HEAD"],check=True)
            self.assertEqual(M["git"](checkout,"rev-parse","FETCH_HEAD").strip(),M["git"](M["ROOT"],"rev-parse","HEAD").strip())
            self.assertEqual(M["git"](checkout,"remote"),b"")
if __name__=="__main__": unittest.main()
