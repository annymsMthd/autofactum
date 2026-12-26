from pathlib import Path
import hashlib, json, runpy, subprocess, sys, tempfile, time, unittest
from unittest.mock import Mock, patch

M=runpy.run_path(str(Path(__file__).with_name("preflight-sql.py")))
METRICS=(b"AUTOFACUM_METRIC memory_peak_bytes=100\n"
         b"AUTOFACUM_METRIC pids_peak=4\n"
         b"AUTOFACUM_METRIC cpu_throttled=2\n"
         b"AUTOFACUM_METRIC oom_kill=0\n")

class SqlPreflightTest(unittest.TestCase):
    def test_policy_pins_offline_locked_sql_commands_and_limits(self):
        p=M["policy"](); self.assertEqual(p["network"],"none"); self.assertEqual(p["swap_bytes"],0)
        self.assertEqual(p["source"],"read-only exact Git archive plus credential-free complete history bundle")
        self.assertEqual(len(p["command"]),4)
        self.assertEqual(p["command"][:2],p["command"][2:])
        self.assertEqual({command[7] for command in p["command"]},{"default_factory_ownership","ownership_migration_failures"})
        self.assertTrue(all(command[1:4]==["test","--offline","--locked"] for command in p["command"]))
        self.assertEqual(p["postgres_memory_bytes"],1073741824)
        self.assertEqual(p["postgres_pids"],128)
        self.assertEqual(p["toolchain_tree_sha256"],M["tree_digest"](M["TOOLCHAIN"]))
        self.assertEqual(p["cleanup_seconds"],60)
        self.assertGreater(p["output_limit_bytes"],0)

    def test_complete_toolchain_digest_detects_file_mode_and_symlink_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); binary=root/"rustdoc"; binary.write_bytes(b"one"); binary.chmod(0o755)
            link=root/"current"; link.symlink_to("rustdoc")
            original=M["tree_digest"](root)
            binary.write_bytes(b"two"); self.assertNotEqual(original,M["tree_digest"](root))
            changed=M["tree_digest"](root); binary.chmod(0o644); self.assertNotEqual(changed,M["tree_digest"](root))
            changed=M["tree_digest"](root); link.unlink(); link.symlink_to("missing"); self.assertNotEqual(changed,M["tree_digest"](root))

    def test_policy_rejects_command_drift(self):
        original=json.loads(M["POLICY_PATH"].read_text())
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp)/"policy.json"; original["command"]=[["cargo","fmt"]]; path.write_text(json.dumps(original))
            with patch.dict(M["policy"].__globals__,POLICY_PATH=path):
                with self.assertRaisesRegex(M["Denied"],"command drift"): M["policy"]()

    def test_policy_denies_suite_drift_and_mismatched_commands(self):
        with tempfile.TemporaryDirectory() as tmp:
            policy=Path(tmp)/"policy.json"; policy.write_bytes(M["POLICY_PATH"].read_bytes())
            suite=Path(tmp)/"suite.sh"
            suite.write_bytes(M["SUITE"].read_bytes().replace(b" --offline --locked",b" --online --locked"))
            with patch.dict(M["policy"].__globals__,POLICY_PATH=policy,SUITE=suite):
                with self.assertRaisesRegex(M["Denied"],"SQL suite drift"): M["policy"]()
                p=json.loads(policy.read_bytes()); p["suite_sha256"]=M["digest"](suite)
                policy.write_text(json.dumps(p))
                with self.assertRaisesRegex(M["Denied"],"SQL suite command drift"): M["policy"]()

    def init_repo(self, repo):
        M["git"](repo,"init","--quiet")
        for file in ("Cargo.lock","rust-toolchain.toml"):
            (repo/file).write_bytes((M["ROOT"]/file).read_bytes())
        self.commit_repo(repo)

    def commit_repo(self, repo):
        M["git"](repo,"add","--all")
        M["git"](repo,"-c","user.name=Fixture","-c","user.email=fixture@example.invalid",
                 "-c","commit.gpgsign=false","commit","--quiet","-m","fixture")

    def test_execute_denies_drift_in_archived_inputs_even_with_matching_checkout(self):
        for file in ("Cargo.lock","rust-toolchain.toml"):
            with self.subTest(file=file), tempfile.TemporaryDirectory() as tmp:
                repo=Path(tmp); self.init_repo(repo)
                path=repo/file; original=path.read_bytes()
                path.write_bytes(b"drift"); self.commit_repo(repo); path.write_bytes(original)
                inspect=Mock()
                with patch.dict(M["execute"].__globals__,ROOT=repo,inspect=inspect):
                    with self.assertRaisesRegex(M["Denied"],f"archived {file} drift"):
                        M["execute"](repo,"HEAD")
                inspect.assert_not_called()

    def test_execute_mounts_verified_snapshot_and_suite_and_binds_loaded_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); repo=root/"repo"; repo.mkdir(); self.init_repo(repo)
            commit=M["git"](repo,"rev-parse","HEAD").strip().decode()
            tree=M["git"](repo,"rev-parse","HEAD^{tree}").strip().decode()
            archived={file:(repo/file).read_bytes() for file in ("Cargo.lock","rust-toolchain.toml")}
            for file in archived: (repo/file).write_bytes(b"dirty checkout")
            policy=repo/"profile.json"; policy_bytes=M["POLICY_PATH"].read_bytes(); policy.write_bytes(policy_bytes)
            suite=repo/"suite.sh"; suite_bytes=M["SUITE"].read_bytes(); suite.write_bytes(suite_bytes)
            def change_checkout(image,deadline):
                policy.write_bytes(b"changed policy"); suite.write_bytes(b"changed suite")
            def check_mounts(cmd,*args):
                mounts={spec.split(",")[2][4:]:Path(spec.split(",")[1][4:])
                        for spec in cmd if spec.startswith("type=bind,")}
                for file,contents in archived.items():
                    self.assertEqual((mounts["/source"]/file).read_bytes(),contents)
                staged=mounts["/suite.sh"]
                self.assertNotEqual(staged,suite)
                self.assertEqual(staged.read_bytes(),suite_bytes)
                self.assertEqual(staged.stat().st_mode & 0o777,0o444)
                self.assertIn(f"type=bind,src={staged},dst=/suite.sh,readonly",cmd)
                self.assertEqual(cmd[-1],"/suite.sh")
                return subprocess.CompletedProcess(cmd,0,METRICS)
            run=subprocess.run
            def fixture_run(cmd,**kwargs):
                if cmd[0]=="docker": return subprocess.CompletedProcess(cmd,0,"","")
                return run(cmd,**kwargs)
            cleanup=Mock()
            with patch.dict(M["execute"].__globals__,ROOT=repo,POLICY_PATH=policy,SUITE=suite,
                            inspect=change_checkout,run_bounded=check_mounts,cleanup_resources=cleanup,
                            container_metrics=lambda *args:M["parse_metrics"](METRICS),
                            disposable_database_count=lambda *args:1), \
                    patch.object(subprocess,"run",side_effect=fixture_run):
                receipt=M["execute"](repo,commit)
            self.assertEqual((receipt["commit"],receipt["treeSha"]),(commit,tree))
            self.assertEqual(receipt["profileSha256"],hashlib.sha256(policy_bytes).hexdigest())
            self.assertEqual(receipt["suiteSha256"],hashlib.sha256(suite_bytes).hexdigest())
            self.assertEqual(receipt["status"],"passed")
            self.assertEqual(receipt["version"],"sql-validation-v1")
            self.assertEqual(receipt["databasePasses"],2)
            self.assertEqual(receipt["disposableDatabasesRemaining"],1)
            cleanup.assert_called_once()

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

    def test_bounded_runner_stops_output_overflow_before_process_exit(self):
        command=[sys.executable,"-c","import sys,time; sys.stdout.write('x'*1000000); sys.stdout.flush(); time.sleep(5)"]
        started=time.monotonic()
        with self.assertRaisesRegex(M["Denied"],"output cap exceeded"):
            M["run_bounded"](command,None,4096,5,0.1)
        self.assertLess(time.monotonic()-started,2)

    def test_bounded_runner_enforces_deadline_then_grace(self):
        started=time.monotonic()
        with self.assertRaisesRegex(M["Denied"],"timed out"):
            M["run_bounded"]([sys.executable,"-c","import time; time.sleep(5)"],None,4096,0.05,0.05)
        elapsed=time.monotonic()-started
        self.assertGreaterEqual(elapsed,0.05); self.assertLess(elapsed,1)

    def test_bounded_runner_returns_command_failure_and_bounded_output(self):
        result=M["run_bounded"]([sys.executable,"-c","import sys; print('failed'); sys.exit(7)"],None,4096,2,0.1)
        self.assertEqual(result.returncode,7); self.assertIn(b"failed",result.stdout)
        self.assertLessEqual(len(result.stdout),4096)

    def test_metrics_fail_closed_when_missing_duplicate_or_invalid(self):
        self.assertEqual(M["parse_metrics"](METRICS)["memory_peak_bytes"],100)
        for output in (b"",METRICS+METRICS.splitlines(keepends=True)[0],METRICS.replace(b"pids_peak=4",b"pids_peak=bad")):
            with self.assertRaises(M["Denied"]): M["parse_metrics"](output)

    def test_resource_breaches_and_oom_are_denied(self):
        metrics=M["parse_metrics"](METRICS)
        M["validate_metrics"](metrics,100,4,"test")
        for changed,message in ((dict(metrics,memory_peak_bytes=101),"memory"),
                                (dict(metrics,pids_peak=5),"PID"),
                                (dict(metrics,oom_kill=1),"OOM")):
            with self.assertRaisesRegex(M["Denied"],message):
                M["validate_metrics"](changed,100,4,"test")

    def test_operation_timeout_reserves_cleanup_budget(self):
        with patch.object(M["time"],"monotonic",return_value=100):
            self.assertEqual(M["operation_timeout"](200,reserve=60,cap=900),40)
            with self.assertRaisesRegex(M["Denied"],"deadline exceeded"):
                M["operation_timeout"](150,reserve=60,cap=900)

    def test_missing_pinned_image_is_denied(self):
        missing=subprocess.CompletedProcess([],1,"","not found")
        with patch.object(M["subprocess"],"run",return_value=missing):
            with self.assertRaisesRegex(M["Denied"],"pinned image unavailable"):
                M["inspect"]("sha256:"+"0"*64,time.monotonic()+5)

    def test_disposable_database_count_requires_only_the_designated_database(self):
        with patch.object(M["subprocess"],"run",return_value=subprocess.CompletedProcess([],0,"1\n","")) as run:
            self.assertEqual(M["disposable_database_count"]("postgres",time.monotonic()+10,1),1)
        command=run.call_args.args[0]
        self.assertEqual(command[:3],["docker","exec","postgres"])
        self.assertIn("datistemplate",command[-1])

    def test_disposable_database_count_denies_query_failure(self):
        for result in (subprocess.CompletedProcess([],1,"","failed"),subprocess.CompletedProcess([],0,"not-a-count\n","")):
            with patch.object(M["subprocess"],"run",return_value=result):
                with self.assertRaisesRegex(M["Denied"],"cleanup query failed"):
                    M["disposable_database_count"]("postgres",time.monotonic()+10,1)

    def test_cleanup_removes_and_verifies_validator_sidecar_and_volume(self):
        calls=[]
        def record(command,**kwargs):
            calls.append(command)
            return subprocess.CompletedProcess(command,0,"","")
        with patch.object(M["subprocess"],"run",side_effect=record):
            M["cleanup_resources"]("validator","postgres","socket",time.monotonic()+10)
        self.assertEqual(calls,[["docker","rm","-f","validator"],
                                ["docker","ps","-a","--filter","name=^/validator$","--format","{{.Names}}"],
                                ["docker","rm","-f","postgres"],
                                ["docker","ps","-a","--filter","name=^/postgres$","--format","{{.Names}}"],
                                ["docker","volume","rm","-f","socket"],
                                ["docker","volume","ls","--filter","name=^socket$","--format","{{.Name}}"]])

    def test_cleanup_denies_when_resource_remains(self):
        def remains(command,**kwargs):
            stdout="validator\n" if command[:3]==["docker","ps","-a"] and any("validator" in part for part in command) else ""
            return subprocess.CompletedProcess(command,0,stdout,"")
        with patch.object(M["subprocess"],"run",side_effect=remains):
            with self.assertRaisesRegex(M["Denied"],"resource remains: validator"):
                M["cleanup_resources"]("validator","postgres","socket",time.monotonic()+10)

    def test_cleanup_denies_when_docker_verification_fails(self):
        def daemon_error(command,**kwargs): return subprocess.CompletedProcess(command,1,"","daemon unavailable")
        with patch.object(M["subprocess"],"run",side_effect=daemon_error):
            with self.assertRaisesRegex(M["Denied"],"cleanup verification failed: validator"):
                M["cleanup_resources"]("validator","postgres","socket",time.monotonic()+10)

    def test_execute_cleans_resources_when_sidecar_setup_fails(self):
        loaded=M["load_policy"](); cleanup=Mock()
        def fake_snapshot(repo,commit,dest): return ("a"*40,"b"*40)
        def fake_history(repo,commit,dest): dest.write_bytes(b"bundle"); return "c"*64
        def fake_run(command,**kwargs):
            if command[:3]==["docker","volume","create"]:
                return subprocess.CompletedProcess(command,0)
            if command[:3]==["docker","run","-d"]:
                raise subprocess.CalledProcessError(1,command)
            raise AssertionError(command)
        replacements={"load_policy":lambda:loaded,"inspect":lambda image,deadline:None,"snapshot":fake_snapshot,
                      "validate_snapshot":lambda source,p:None,
                      "history_bundle":fake_history,"cleanup_resources":cleanup}
        with patch.dict(M["execute"].__globals__,replacements), patch.object(M["subprocess"],"run",side_effect=fake_run):
            with self.assertRaises(subprocess.CalledProcessError): M["execute"](M["ROOT"],"HEAD")
        cleanup.assert_called_once()
        self.assertEqual(len(cleanup.call_args.args),4)

if __name__=="__main__": unittest.main()
