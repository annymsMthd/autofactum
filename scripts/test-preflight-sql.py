from pathlib import Path
import contextlib, hashlib, io, shutil, json, runpy, subprocess, sys, tempfile, time, unittest
from unittest.mock import Mock, patch

M=runpy.run_path(str(Path(__file__).with_name("preflight-sql.py")))
METRICS=(b"AUTOFACUM_METRIC memory_peak_bytes=100\n"
         b"AUTOFACUM_METRIC pids_peak=4\n"
         b"AUTOFACUM_METRIC cpu_throttled=2\n"
         b"AUTOFACUM_METRIC oom_kill=0\n")

def proof(groups=None):
    if groups is None:
        groups=[[M["FRESH"],*[f"fresh_{i}" for i in range(13)]],
                [M["UPGRADE_REPEAT"],*sorted(M["ROLLBACKS"]),"legacy_a","legacy_b"]]
    return "".join("".join(f"test {name} ... ok\n" for name in cases)+
                   f"test result: ok. {expected} passed; 0 failed; 0 ignored; 0 measured; "
                   "0 filtered out; finished in 0.01s\n"
                   for expected,cases in zip((14,9),groups)).encode()

class SqlPreflightTest(unittest.TestCase):
    def test_policy_pins_offline_locked_sql_commands_and_limits(self):
        p=M["policy"](); self.assertEqual(p["network"],"none"); self.assertEqual(p["swap_bytes"],0)
        self.assertIn("independently trusted",p["source"])
        self.assertEqual(len(p["command"]),2)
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
        trusted_commit=json.loads(M["POLICY_PATH"].read_text()).get("trustedCommit")
        for file in ("Cargo.lock","rust-toolchain.toml"):
            source_commit="05a5e51f9a16e4e0b09377e7631c6096d2574cdf" if file=="Cargo.lock" else trusted_commit
            raw=M["git"](M["ROOT"],"show",f"{source_commit}:{file}") if source_commit else (M["ROOT"]/file).read_bytes()
            (repo/file).write_bytes(raw)
        migrations=repo/"crates/storage/migrations"; migrations.mkdir(parents=True)
        (migrations/"0001_fixture.sql").write_text("SELECT 1;")
        generated=repo/"crates/storage/tests/fixtures/receipt_shape.sql"
        generated.parent.mkdir(parents=True)
        generated.write_text("SELECT 1;\n")
        self.commit_repo(repo)

    def trusted_repo(self, root):
        trusted=root/"trusted"; trusted.mkdir(); self.init_repo(trusted)
        for path in (M["POLICY_PATH"],M["SUITE"],Path(M["__file__"])):
            copied=trusted/path.relative_to(M["ROOT"])
            copied.parent.mkdir(parents=True,exist_ok=True)
            shutil.copyfile(path,copied)
        fixture=trusted/"crates/storage/tests/default_factory_ownership.rs"
        fixture.parent.mkdir(parents=True,exist_ok=True); fixture.write_bytes(b"trusted fixture")
        self.commit_repo(trusted)
        return trusted,M["git"](trusted,"rev-parse","HEAD").strip().decode()

    def commit_repo(self, repo):
        M["git"](repo,"add","--all")
        M["git"](repo,"-c","user.name=Fixture","-c","user.email=fixture@example.invalid",
                 "-c","commit.gpgsign=false","commit","--quiet","-m","fixture")

    def test_execute_denies_drift_in_archived_inputs_even_with_matching_checkout(self):
        for file in ("Cargo.lock","rust-toolchain.toml"):
            with self.subTest(file=file), tempfile.TemporaryDirectory() as tmp:
                root=Path(tmp); repo=root/"candidate"; repo.mkdir(); self.init_repo(repo)
                trusted,pin=self.trusted_repo(root)
                path=repo/file; original=path.read_bytes()
                path.write_bytes(b"drift"); self.commit_repo(repo); path.write_bytes(original)
                inspect=Mock()
                with patch.dict(M["execute"].__globals__,ROOT=trusted,inspect=inspect):
                    with self.assertRaisesRegex(M["Denied"],f"archived {file} drift"):
                        M["execute"](repo,"HEAD",pin)
                inspect.assert_not_called()

    def test_execute_mounts_verified_snapshot_and_suite_and_binds_loaded_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); repo=root/"repo"; repo.mkdir(); self.init_repo(repo)
            trusted,pin=self.trusted_repo(root)
            policy=trusted/M["POLICY_PATH"].relative_to(M["ROOT"]); policy_bytes=policy.read_bytes()
            suite=trusted/M["SUITE"].relative_to(M["ROOT"]); suite_bytes=suite.read_bytes()
            candidate_only=repo/"scripts"; candidate_only.mkdir()
            (candidate_only/"preflight-sql-suite.sh").write_bytes(b"candidate suite")
            candidate_policy=repo/policy.relative_to(trusted)
            candidate_policy.parent.mkdir(parents=True); candidate_policy.write_bytes(b"candidate policy")
            candidate_fixture=repo/"crates/storage/tests"; candidate_fixture.mkdir(exist_ok=True)
            (candidate_fixture/"default_factory_ownership.rs").write_bytes(b"candidate fixture")
            self.commit_repo(repo)
            commit=M["git"](repo,"rev-parse","HEAD").strip().decode()
            tree=M["git"](repo,"rev-parse","HEAD^{tree}").strip().decode()
            (repo/"crates/storage/migrations/0001_fixture.sql").write_text("dirty checkout")
            def change_checkout(image,deadline):
                policy.write_bytes(b"changed policy"); suite.write_bytes(b"changed suite")
            def check_mounts(cmd,*args):
                mounts={spec.split(",")[2][4:]:Path(spec.split(",")[1][4:])
                        for spec in cmd if spec.startswith("type=bind,")}
                self.assertNotIn("/source",mounts)
                self.assertEqual((mounts["/migrations"]/"0001_fixture.sql").read_text(),"SELECT 1;")
                self.assertEqual((mounts["/trusted"]/policy.relative_to(trusted)).read_bytes(),policy_bytes)
                self.assertEqual((mounts["/trusted"]/"crates/storage/tests/default_factory_ownership.rs").read_bytes(),
                                 b"trusted fixture")
                staged=mounts["/suite.sh"]
                self.assertNotEqual(staged,suite)
                self.assertEqual(staged.read_bytes(),suite_bytes)
                self.assertEqual(staged.stat().st_mode & 0o777,0o444)
                self.assertIn(f"type=bind,src={staged},dst=/suite.sh,readonly",cmd)
                self.assertEqual(cmd[-1],"/suite.sh")
                return subprocess.CompletedProcess(cmd,0,proof()+METRICS)
            run=subprocess.run
            def fixture_run(cmd,**kwargs):
                if cmd[0]=="docker": return subprocess.CompletedProcess(cmd,0,"","")
                return run(cmd,**kwargs)
            cleanup=Mock()
            with patch.dict(M["execute"].__globals__,ROOT=trusted,POLICY_PATH=policy,SUITE=suite,
                            inspect=change_checkout,run_bounded=check_mounts,cleanup_resources=cleanup,
                            container_metrics=lambda *args:M["parse_metrics"](METRICS),
                            disposable_database_count=lambda *args:1), \
                    patch.object(subprocess,"run",side_effect=fixture_run):
                receipt=M["execute"](repo,commit,pin)
            self.assertEqual((receipt["commit"],receipt["treeSha"]),(commit,tree))
            self.assertEqual(receipt["profileSha256"],hashlib.sha256(policy_bytes).hexdigest())
            self.assertEqual(receipt["suiteSha256"],hashlib.sha256(suite_bytes).hexdigest())
            self.assertEqual(receipt["status"],"passed")
            self.assertEqual(receipt["version"],"sql-validation-v1")
            self.assertEqual(receipt["fixtureChecks"],["fresh","populated-upgrade","same-database-repeat","rollback"])
            self.assertEqual(receipt["disposableDatabasesRemaining"],1)
            self.assertEqual(receipt["generatedFixtureSha256"],
                             hashlib.sha256(b"SELECT 1;\n").hexdigest())
            cleanup.assert_called_once()

    def test_snapshot_is_exact_tree_and_denies_other_repository(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest=Path(tmp)/"snapshot"; dest.mkdir(); commit,tree=M["snapshot"](M["ROOT"],"HEAD",dest)
            self.assertRegex(commit,"^[a-f0-9]{40}$")
            self.assertEqual(tree,M["git"](M["ROOT"],"rev-parse","HEAD^{tree}").strip().decode())
            self.assertFalse((dest/".git").exists())
            path=dest/"Cargo.lock"; path.write_bytes(b"modified")
            with self.assertRaisesRegex(M["Denied"],"content drift"):
                M["verify_extracted_tree"](M["ROOT"],tree,dest)
            path.unlink()
            with self.assertRaisesRegex(M["Denied"],"paths do not match"):
                M["verify_extracted_tree"](M["ROOT"],tree,dest)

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

    def test_suite_emits_complete_line_delimited_metrics(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp)
            for path,value in {"memory.peak":"100", "pids.peak":"4", "cpu.stat":"nr_throttled 2",
                               "memory.events":"oom_kill 0"}.items():
                (root/path).write_text(value+"\n")
            suite=M["SUITE"].read_text()
            function=suite[suite.index("report_metrics() {"):suite.index("trap report_metrics")]
            function=function.replace("/sys/fs/cgroup/",str(root)+"/")
            emitted=subprocess.check_output(["/bin/bash","-c",function+"report_metrics"])
            self.assertEqual(emitted,METRICS)
            self.assertEqual(M["parse_metrics"](emitted)["oom_kill"],0)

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
        self.assertEqual(command[:5],["docker","exec","-e","PGPASSWORD=postgres","postgres"])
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

    def test_snapshot_rejects_archive_export_ignore_before_docker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp); repo=root/"candidate"; repo.mkdir(); self.init_repo(repo)
            (repo/".gitattributes").write_text("Cargo.lock export-ignore\n"); self.commit_repo(repo)
            dest=root/"snapshot"; dest.mkdir()
            with self.assertRaisesRegex(M["Denied"],"paths do not match"):
                M["snapshot"](repo,"HEAD",dest)

    def test_candidate_cannot_select_its_own_trusted_checkout(self):
        with self.assertRaisesRegex(M["Denied"],"separate operator-trusted checkout"):
            M["execute"](M["ROOT"],"HEAD","0"*40)

    def test_positive_proof_requires_fresh_upgrade_repeat_and_rollback(self):
        self.assertEqual(len(M["parse_fixture_proof"](proof())),4)
        for output in [METRICS,proof().replace(M["FRESH"].encode(),b"unrelated"),
                       proof().replace(M["UPGRADE_REPEAT"].encode(),b"populated_upgrade_only"),
                       proof().replace(next(iter(M["ROLLBACKS"])).encode(),b"unrelated"),
                       proof().replace(b"0 ignored",b"1 ignored"),
                       proof().replace(b"test "+M["FRESH"].encode(),b"spoof test "+M["FRESH"].encode())]:
            with self.assertRaises(M["Denied"]):
                M["parse_fixture_proof"](output)

    def test_execute_failure_paths_never_relay_candidate_output_and_cleanup(self):
        for mode in ("setup","test","no-proof"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                root=Path(tmp); repo=root/"candidate"; repo.mkdir(); self.init_repo(repo)
                trusted,pin=self.trusted_repo(root)
                cleanup=Mock(); real_run=subprocess.run
                def fake_run(command,**kwargs):
                    if command[:3]==["docker","run","-d"] and mode=="setup":
                        raise subprocess.CalledProcessError(1,command,stderr=b"UNSAFE")
                    if command[0]=="docker":
                        self.assertIs(kwargs.get("stderr"),subprocess.DEVNULL)
                        return subprocess.CompletedProcess(command,0)
                    return real_run(command,**kwargs)
                unsafe=METRICS+b"\x1b[2JUNSAFE candidate SQL message\n"
                with patch.dict(M["execute"].__globals__,ROOT=trusted,
                               POLICY_PATH=trusted/M["POLICY_PATH"].relative_to(M["ROOT"]),
                               SUITE=trusted/M["SUITE"].relative_to(M["ROOT"]),
                               inspect=lambda *args:None,cleanup_resources=cleanup,
                               run_bounded=lambda *args:subprocess.CompletedProcess([],mode=="test",unsafe)), \
                     patch.object(subprocess,"run",side_effect=fake_run), contextlib.redirect_stderr(io.StringIO()) as stderr:
                    expected=subprocess.CalledProcessError if mode=="setup" else M["Denied"]
                    with self.assertRaises(expected) as denied: M["execute"](repo,"HEAD",pin)
                self.assertNotIn("UNSAFE",str(denied.exception))
                self.assertEqual(stderr.getvalue(),"")
                cleanup.assert_called_once()
                self.assertEqual(len(cleanup.call_args.args),4)

if __name__=="__main__": unittest.main()
