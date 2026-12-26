#!/usr/bin/env python3
"""Run pinned SQL migration checks in a credential-free offline container."""
import argparse, hashlib, json, os, re, selectors, shlex, stat, subprocess, sys, tempfile, time
from pathlib import Path
from uuid import uuid4

ROOT = Path(__file__).resolve().parent.parent
POLICY_PATH = ROOT / "crates/script-runner/src/sql-profile-v1.json"
SUITE = ROOT / "scripts/preflight-sql-suite.sh"
TOOLCHAIN = Path.home() / ".rustup/toolchains/1.92.0-x86_64-unknown-linux-gnu"
REGISTRY = Path.home() / ".cargo/registry"
TOOLS = {
 "rustc_sha256": TOOLCHAIN/"bin/rustc", "cargo_sha256": TOOLCHAIN/"bin/cargo",
 "rustfmt_sha256": TOOLCHAIN/"bin/rustfmt", "clippy_driver_sha256": TOOLCHAIN/"bin/clippy-driver",
}

class Denied(RuntimeError): pass
def require(ok, message):
    if not ok: raise Denied(message)
def digest(path):
    h=hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda:f.read(1024*1024), b""): h.update(block)
    return h.hexdigest()
def tree_digest(root):
    h=hashlib.sha256()
    for path in sorted(root.rglob("*")):
        relative=str(path.relative_to(root)).encode(); metadata=path.lstat(); mode=stat.S_IMODE(metadata.st_mode)
        if path.is_symlink(): payload=b"L\0"+os.readlink(path).encode()
        elif path.is_dir(): payload=b"D\0"
        elif path.is_file(): payload=b"F\0"+bytes.fromhex(digest(path))
        else: raise Denied("unsupported toolchain entry")
        h.update(relative+b"\0"+str(mode).encode()+b"\0"+payload+b"\0")
    return h.hexdigest()
def load_policy():
    raw=POLICY_PATH.read_bytes()
    p=json.loads(raw)
    require(p["image_id"].startswith("sha256:") and p["postgres_image_id"].startswith("sha256:"), "unpinned image")
    for key,path in TOOLS.items(): require(path.is_file() and digest(path)==p[key], key+" drift")
    require(REGISTRY.is_dir() and TOOLCHAIN.is_dir(), "offline Rust inputs unavailable")
    require(tree_digest(TOOLCHAIN)==p["toolchain_tree_sha256"], "complete Rust toolchain drift")
    expected=[["cargo","test","--offline","--locked","-p","autofactum-storage","--test","default_factory_ownership","--","--test-threads=1"],
      ["cargo","test","--offline","--locked","-p","autofactum-storage","--test","ownership_migration_failures","--","--test-threads=1"],
      ["cargo","test","--offline","--locked","-p","autofactum-storage","--test","default_factory_ownership","--","--test-threads=1"],
      ["cargo","test","--offline","--locked","-p","autofactum-storage","--test","ownership_migration_failures","--","--test-threads=1"]]
    require(p["command"]==expected, "SQL command drift")
    suite=SUITE.read_bytes()
    suite_sha=hashlib.sha256(suite).hexdigest()
    require(suite_sha==p["suite_sha256"], "SQL suite drift")
    commands="".join(shlex.join(["/toolchain/bin/"+argv[0],*argv[1:]])+"\n" for argv in p["command"])
    require(suite.endswith(("cd /work/source\n"+commands).encode()), "SQL suite command drift")
    return p,hashlib.sha256(raw).hexdigest(),suite,suite_sha
def policy():
    return load_policy()[0]
def validate_snapshot(source,p):
    for filename,key in (("Cargo.lock","cargo_lock_sha256"),("rust-toolchain.toml","rust_toolchain_sha256")):
        path=source/filename
        require(path.is_file() and digest(path)==p[key], "archived "+filename+" drift or missing")
def git(repo,*args): return subprocess.check_output(["/usr/bin/git","-C",str(repo),*args])
def snapshot(repo,commit,dest):
    require(repo.resolve()==ROOT.resolve(), "only this repository is admitted")
    sha=git(repo,"rev-parse","--verify",commit+"^{commit}").strip().decode()
    require(re.fullmatch("[a-f0-9]{40}",sha), "invalid source commit")
    a=subprocess.Popen(["/usr/bin/git","-C",str(repo),"archive","--format=tar",sha],stdout=subprocess.PIPE)
    x=subprocess.run(["/usr/bin/tar","-x","--no-same-owner","--no-same-permissions","-C",str(dest)],stdin=a.stdout)
    a.stdout.close(); require(x.returncode==0 and a.wait()==0, "source snapshot failed")
    require(not any(p.is_symlink() for p in dest.rglob("*")), "source symlink denied")
    return sha,git(repo,"rev-parse",sha+"^{tree}").strip().decode()
def history_bundle(repo,commit,dest):
    sha=git(repo,"rev-parse","--verify",commit+"^{commit}").strip().decode()
    require(sha==git(repo,"rev-parse","HEAD^{commit}").strip().decode(),"source commit is not checked-out HEAD")
    subprocess.run(["/usr/bin/git","-C",str(repo),"bundle","create",str(dest),"HEAD"],check=True)
    verify=subprocess.run(["/usr/bin/git","bundle","verify",str(dest)],capture_output=True)
    require(verify.returncode==0,"source history bundle failed verification")
    require(dest.is_file() and dest.stat().st_size>0,"source history bundle missing")
    require(git(repo,"bundle","list-heads",str(dest),"HEAD").split()==[sha.encode(),b"HEAD"],
            "source history bundle HEAD drift")
    return digest(dest)
def operation_timeout(deadline, reserve=0, cap=30):
    remaining=deadline-time.monotonic()-reserve
    require(remaining>0,"SQL validation deadline exceeded")
    return min(cap,remaining)
def inspect(image,deadline):
    r=subprocess.run(["docker","image","inspect",image,"--format","{{.Id}}"],text=True,capture_output=True,
                     timeout=operation_timeout(deadline))
    require(r.returncode==0 and r.stdout.strip()==image, "pinned image unavailable")
def stop_process(proc, container_name, grace_seconds):
    if container_name:
        action="stop" if grace_seconds else "kill"
        command=["docker",action]
        if grace_seconds: command += ["--time",str(grace_seconds)]
        command.append(container_name)
        try:
            stopped=subprocess.run(command,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,
                                   timeout=grace_seconds+5 if grace_seconds else 5)
        except subprocess.TimeoutExpired:
            stopped=None
        if stopped is None or stopped.returncode!=0:
            subprocess.run(["docker","kill",container_name],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=5)
    else:
        proc.terminate()
        try: proc.wait(timeout=grace_seconds)
        except subprocess.TimeoutExpired: proc.kill()
    try: proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill(); proc.wait(timeout=5)
def run_bounded(command, container_name, output_limit, deadline_seconds, kill_grace_seconds):
    proc=subprocess.Popen(command,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
    output=bytearray(); started=time.monotonic(); selector=selectors.DefaultSelector()
    selector.register(proc.stdout,selectors.EVENT_READ)
    try:
        while True:
            elapsed=time.monotonic()-started
            if elapsed>=deadline_seconds and proc.poll() is None:
                stop_process(proc,container_name,kill_grace_seconds)
                raise Denied("SQL validation timed out")
            events=selector.select(timeout=min(.25,max(0,deadline_seconds-elapsed)))
            for key,_ in events:
                chunk=os.read(key.fileobj.fileno(),65536)
                if not chunk:
                    selector.unregister(key.fileobj)
                    continue
                if len(output)+len(chunk)>output_limit:
                    stop_process(proc,container_name,0)
                    raise Denied("SQL validation output cap exceeded")
                output.extend(chunk)
            if proc.poll() is not None and not selector.get_map(): break
        return subprocess.CompletedProcess(command,proc.returncode,bytes(output),b"")
    finally:
        selector.close()
        if proc.poll() is None: stop_process(proc,container_name,0)
        proc.stdout.close()
def parse_metrics(output):
    pairs=re.findall(rb"AUTOFACUM_METRIC ([a-z_]+)=([0-9]+)",output)
    require(len(pairs)==4,"missing or duplicate resource metrics")
    metrics={k.decode():int(v) for k,v in pairs}
    require(set(metrics)=={"memory_peak_bytes","pids_peak","cpu_throttled","oom_kill"},"missing or invalid resource metrics")
    return metrics
def validate_metrics(metrics,memory_limit,pids_limit,label):
    require(metrics["memory_peak_bytes"]<=memory_limit,label+" memory limit exceeded")
    require(metrics["pids_peak"]<=pids_limit,label+" PID limit exceeded")
    require(metrics["oom_kill"]==0,label+" OOM kill detected")
def container_metrics(name,deadline,reserve):
    script="""printf 'AUTOFACUM_METRIC memory_peak_bytes=%s\\n' "$(cat /sys/fs/cgroup/memory.peak)"
printf 'AUTOFACUM_METRIC pids_peak=%s\\n' "$(cat /sys/fs/cgroup/pids.peak)"
awk '/^nr_throttled / {printf "AUTOFACUM_METRIC cpu_throttled=%s\\n", $2}' /sys/fs/cgroup/cpu.stat
awk '/^oom_kill / {printf "AUTOFACUM_METRIC oom_kill=%s\\n", $2}' /sys/fs/cgroup/memory.events"""
    result=subprocess.run(["docker","exec",name,"sh","-c",script],capture_output=True,
                          timeout=operation_timeout(deadline,reserve))
    require(result.returncode==0,"PostgreSQL resource metrics unavailable")
    return parse_metrics(result.stdout)
def disposable_database_count(name,deadline,reserve):
    result=subprocess.run(["docker","exec",name,"psql","-U","postgres","-d","autofactum_test","-Atc",
                           "SELECT count(*) FROM pg_database WHERE datallowconn AND NOT datistemplate AND datname <> 'postgres'"],
                          text=True,capture_output=True,timeout=operation_timeout(deadline,reserve))
    require(result.returncode==0 and result.stdout.strip().isdigit(),"SQL cleanup query failed")
    return int(result.stdout.strip())

def cleanup_resources(name,pg,volume,deadline):
    failures=[]
    resources=((name,["docker","rm","-f",name],
                ["docker","ps","-a","--filter",f"name=^/{name}$","--format","{{.Names}}"]),
               (pg,["docker","rm","-f",pg],
                ["docker","ps","-a","--filter",f"name=^/{pg}$","--format","{{.Names}}"]),
               (volume,["docker","volume","rm","-f",volume],
                ["docker","volume","ls","--filter",f"name=^{volume}$","--format","{{.Name}}"]))
    for resource,removal,verification in resources:
        try:
            removed=subprocess.run(removal,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,
                                   timeout=operation_timeout(deadline,cap=4))
        except (subprocess.TimeoutExpired,Denied):
            removed=None
        try:
            checked=subprocess.run(verification,text=True,capture_output=True,
                                   timeout=operation_timeout(deadline,cap=4))
        except subprocess.TimeoutExpired:
            checked=None; failures.append("cleanup verification timed out: "+resource)
        except Denied:
            checked=None; failures.append("cleanup deadline exceeded: "+resource)
        if checked is not None:
            if checked.returncode!=0: failures.append("cleanup verification failed: "+resource)
            elif resource in checked.stdout.splitlines(): failures.append("resource remains: "+resource)
            elif removed is None: failures.append("cleanup command timed out without confirmed removal: "+resource)
    require(not failures,"; ".join(failures))
def execute(repo,commit):
    p,profile_sha,suite_bytes,suite_sha=load_policy()
    started=time.monotonic(); deadline=started+p["deadline_seconds"]; reserve=p["cleanup_seconds"]
    name="autofactum-sql-"+uuid4().hex[:12]; volume=name+"-socket"; pg=name+"-postgres"
    with tempfile.TemporaryDirectory(prefix="autofactum-sql-") as tmp:
        source=Path(tmp)/"source"; source.mkdir(mode=0o700)
        commit_sha,tree_sha=snapshot(repo,commit,source)
        validate_snapshot(source,p)
        history=Path(tmp)/"history.bundle"; history_sha=history_bundle(repo,commit_sha,history)
        suite=Path(tmp)/"suite.sh"; suite.write_bytes(suite_bytes)
        os.chmod(source,0o555); os.chmod(history,0o444); os.chmod(suite,0o444)
        inspect(p["image_id"],deadline); inspect(p["postgres_image_id"],deadline)
        try:
            subprocess.run(["docker","volume","create",volume],check=True,stdout=subprocess.DEVNULL,
                           timeout=operation_timeout(deadline,reserve))
            subprocess.run(["docker","run","-d","--name",pg,"--network","none","--read-only",
              "--cap-drop","ALL","--cap-add","CHOWN","--cap-add","FOWNER","--cap-add","SETUID",
              "--cap-add","SETGID","--cap-add","DAC_OVERRIDE","--security-opt","no-new-privileges",
              "--cpus",str(p["postgres_cpu_quota"]),"--memory",str(p["postgres_memory_bytes"]),
              "--memory-swap",str(p["postgres_memory_bytes"]),"--pids-limit",str(p["postgres_pids"]),
              "--shm-size",str(p["postgres_shm_bytes"]),
              "--tmpfs","/var/lib/postgresql/data:rw,nosuid,nodev,size=1073741824",
              "--tmpfs","/tmp:rw,nosuid,nodev,size=67108864","-v",volume+":/run/postgresql",
              "-e","POSTGRES_DB=autofactum_test","-e","POSTGRES_USER=postgres","-e","POSTGRES_PASSWORD=postgres",
              p["postgres_image_id"],"postgres","-c","listen_addresses="],
              check=True,stdout=subprocess.DEVNULL,timeout=operation_timeout(deadline,reserve))
            ready=False
            for _ in range(80):
                q=subprocess.run(["docker","exec",pg,"pg_isready","-h","/run/postgresql","-U","postgres","-d","autofactum_test"],
                                 stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,
                                 timeout=operation_timeout(deadline,reserve,2))
                if q.returncode==0: ready=True; break
                time.sleep(.25)
            require(ready,"disposable PostgreSQL did not become ready")
            mounts=[(source,"/source"),(history,"/history.bundle"),(TOOLCHAIN,"/toolchain"),(REGISTRY,"/registry"),(suite,"/suite.sh")]
            cmd=["docker","run","--rm","--name",name,"--network","none","--read-only","--user",p["user"],
              "--cap-drop","ALL","--security-opt","no-new-privileges","--cpus",str(p["cpu_quota"]),
              "--memory",str(p["memory_bytes"]),"--memory-swap",str(p["memory_bytes"]),"--pids-limit",str(p["pids"]),
              "--shm-size",str(p["shm_bytes"]),"--tmpfs",f"/work:rw,exec,nosuid,nodev,size={p['work_tmpfs_bytes']}",
              "--tmpfs","/tmp:rw,exec,nosuid,nodev,size=67108864","-v",volume+":/postgres:ro"]
            for origin,target in mounts: cmd += ["--mount",f"type=bind,src={origin},dst={target},readonly"]
            cmd += ["--entrypoint","/bin/bash",p["image_id"],"/suite.sh"]
            result=run_bounded(cmd,name,p["output_limit_bytes"],
                               operation_timeout(deadline,reserve,p["deadline_seconds"]),
                               p["kill_grace_seconds"])
            output=result.stdout
            if result.returncode!=0:
                sys.stderr.buffer.write(b"--- validator output (tail) ---\n"+output[-65536:])
                raise Denied("SQL validation failed")
            metrics=parse_metrics(output); postgres_metrics=container_metrics(pg,deadline,reserve)
            database_count=disposable_database_count(pg,deadline,reserve)
            require(database_count==1,"SQL test databases were not cleaned up")
            validate_metrics(metrics,p["memory_bytes"],p["pids"],"SQL validator")
            validate_metrics(postgres_metrics,p["postgres_memory_bytes"],p["postgres_pids"],"PostgreSQL sidecar")
            return {"version":"sql-validation-v1","status":"passed","commit":commit_sha,"treeSha":tree_sha,
              "profileSha256":profile_sha,"suiteSha256":suite_sha,"historySha256":history_sha,
              "commandSha256":hashlib.sha256(json.dumps(p["command"],separators=(",",":")).encode()).hexdigest(),
              "memoryPeakBytes":metrics["memory_peak_bytes"]+postgres_metrics["memory_peak_bytes"],
              "validatorMemoryPeakBytes":metrics["memory_peak_bytes"],"postgresMemoryPeakBytes":postgres_metrics["memory_peak_bytes"],
              "pidsPeak":metrics["pids_peak"]+postgres_metrics["pids_peak"],
              "validatorPidsPeak":metrics["pids_peak"],"postgresPidsPeak":postgres_metrics["pids_peak"],
              "cpuThrottled":metrics["cpu_throttled"]+postgres_metrics["cpu_throttled"],
              "oomKills":metrics["oom_kill"]+postgres_metrics["oom_kill"],
              "databasePasses":2,"disposableDatabasesRemaining":database_count,
              "seconds":round(time.monotonic()-started,3)}
        finally:
            cleanup_resources(name,pg,volume,deadline)
def main():
    ap=argparse.ArgumentParser(description=__doc__,allow_abbrev=False); sub=ap.add_subparsers(dest="command",required=True)
    sub.add_parser("profile",allow_abbrev=False); run=sub.add_parser("run",allow_abbrev=False)
    run.add_argument("--repository",type=Path,required=True); run.add_argument("--commit",required=True)
    a=ap.parse_args(); value=policy() if a.command=="profile" else execute(a.repository,a.commit)
    print(json.dumps(value,sort_keys=True,separators=(",",":")))
if __name__=="__main__":
    try: main()
    except (Denied,OSError,ValueError,KeyError,TypeError,subprocess.SubprocessError) as e:
        print("SQL validation denied: "+(str(e) if isinstance(e,Denied) else type(e).__name__),file=sys.stderr); sys.exit(1)
