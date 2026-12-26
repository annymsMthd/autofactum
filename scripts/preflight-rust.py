#!/usr/bin/env python3
"""Run pinned Rust checks in a credential-free offline container."""
import argparse, hashlib, json, os, re, subprocess, sys, tempfile, time
from pathlib import Path
from uuid import uuid4

ROOT = Path(__file__).resolve().parent.parent
POLICY_PATH = ROOT / "crates/script-runner/src/rust-profile-v1.json"
SUITE = ROOT / "scripts/preflight-rust-suite.sh"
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
    for path in sorted(p for p in root.rglob("*") if p.is_file()):
        h.update(str(path.relative_to(root)).encode()+b"\0"); h.update(bytes.fromhex(digest(path)))
    return h.hexdigest()
def policy():
    p=json.loads(POLICY_PATH.read_text())
    require(p["image_id"].startswith("sha256:") and p["postgres_image_id"].startswith("sha256:"), "unpinned image")
    for key,path in TOOLS.items(): require(path.is_file() and digest(path)==p[key], key+" drift")
    require(REGISTRY.is_dir() and TOOLCHAIN.is_dir(), "offline Rust inputs unavailable")
    require(digest(ROOT/"Cargo.lock")==p["cargo_lock_sha256"], "Cargo.lock drift")
    require(digest(ROOT/"rust-toolchain.toml")==p["rust_toolchain_sha256"], "Rust toolchain declaration drift")
    expected=[["cargo","fmt","--check"],
      ["cargo","clippy","--offline","--locked","--workspace","--all-targets","--all-features","--","-D","warnings"],
      ["cargo","test","--offline","--locked","--workspace","--all-features"]]
    require(p["command"]==expected, "Rust command drift")
    return p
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
    return digest(dest)
def inspect(image):
    r=subprocess.run(["docker","image","inspect",image,"--format","{{.Id}}"],text=True,capture_output=True)
    require(r.returncode==0 and r.stdout.strip()==image, "pinned image unavailable")
def execute(repo,commit):
    p=policy(); inspect(p["image_id"]); inspect(p["postgres_image_id"])
    name="autofactum-rust-"+uuid4().hex[:12]; volume=name+"-socket"; pg=name+"-postgres"; started=time.monotonic()
    with tempfile.TemporaryDirectory(prefix="autofactum-rust-") as tmp:
        source=Path(tmp)/"source"; source.mkdir(mode=0o700)
        commit_sha,tree_sha=snapshot(repo,commit,source)
        history=Path(tmp)/"history.bundle"; history_sha=history_bundle(repo,commit_sha,history)
        os.chmod(source,0o555); os.chmod(history,0o444)
        subprocess.run(["docker","volume","create",volume],check=True,stdout=subprocess.DEVNULL)
        try:
            subprocess.run(["docker","run","-d","--name",pg,"--network","none","--read-only",
              "--cap-drop","ALL","--cap-add","CHOWN","--cap-add","FOWNER","--cap-add","SETUID",
              "--cap-add","SETGID","--cap-add","DAC_OVERRIDE","--security-opt","no-new-privileges",
              "--tmpfs","/var/lib/postgresql/data:rw,nosuid,nodev,size=1073741824",
              "--tmpfs","/tmp:rw,nosuid,nodev,size=67108864","-v",volume+":/run/postgresql",
              "-e","POSTGRES_DB=autofactum_test","-e","POSTGRES_USER=postgres","-e","POSTGRES_PASSWORD=postgres",
              p["postgres_image_id"],"postgres","-c","listen_addresses="],
              check=True,stdout=subprocess.DEVNULL)
            ready=False
            for _ in range(80):
                q=subprocess.run(["docker","exec",pg,"pg_isready","-h","/run/postgresql","-U","postgres","-d","autofactum_test"],
                                 stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
                if q.returncode==0: ready=True; break
                time.sleep(.25)
            require(ready,"disposable PostgreSQL did not become ready")
            mounts=[(source,"/source"),(history,"/history.bundle"),(TOOLCHAIN,"/toolchain"),(REGISTRY,"/registry"),(SUITE,"/suite.sh")]
            cmd=["docker","run","--rm","--name",name,"--network","none","--read-only","--user",p["user"],
              "--cap-drop","ALL","--security-opt","no-new-privileges","--cpus",str(p["cpu_quota"]),
              "--memory",str(p["memory_bytes"]),"--memory-swap",str(p["memory_bytes"]),"--pids-limit",str(p["pids"]),
              "--shm-size",str(p["shm_bytes"]),"--tmpfs",f"/work:rw,exec,nosuid,nodev,size={p['work_tmpfs_bytes']}",
              "--tmpfs","/tmp:rw,exec,nosuid,nodev,size=67108864","-v",volume+":/postgres:ro"]
            for origin,target in mounts: cmd += ["--mount",f"type=bind,src={origin},dst={target},readonly"]
            cmd += ["--entrypoint","/bin/bash",p["image_id"],"/suite.sh"]
            try: result=subprocess.run(cmd,capture_output=True,timeout=p["deadline_seconds"]+p["kill_grace_seconds"])
            except subprocess.TimeoutExpired:
                subprocess.run(["docker","kill",name],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
                raise Denied("Rust validation timed out")
            output=result.stdout+result.stderr
            require(len(output)<=p["output_limit_bytes"],"Rust validation output cap exceeded")
            if result.returncode!=0:
                sys.stderr.buffer.write(b"--- validator stdout (tail) ---\n"+result.stdout[-65536:])
                sys.stderr.buffer.write(b"\n--- validator stderr (tail) ---\n"+result.stderr[-65536:])
                raise Denied("Rust validation failed")
            metrics={k.decode():int(v) for k,v in re.findall(rb"AUTOFACUM_METRIC ([a-z_]+)=([0-9]+)",output)}
            require(set(metrics)=={"memory_peak_bytes","pids_peak","cpu_throttled","oom_kill"},"missing resource metrics")
            require(metrics["memory_peak_bytes"]<=p["memory_bytes"] and metrics["pids_peak"]<=p["pids"],"resource limit exceeded")
            return {"version":"rust-validation-v1","status":"passed","commit":commit_sha,"treeSha":tree_sha,
              "profileSha256":hashlib.sha256(POLICY_PATH.read_bytes()).hexdigest(),"historySha256":history_sha,
              "commandSha256":hashlib.sha256(json.dumps(p["command"],separators=(",",":")).encode()).hexdigest(),
              "memoryPeakBytes":metrics["memory_peak_bytes"],"pidsPeak":metrics["pids_peak"],
              "cpuThrottled":metrics["cpu_throttled"],"oomKills":metrics["oom_kill"],"seconds":round(time.monotonic()-started,3)}
        finally:
            subprocess.run(["docker","rm","-f",pg],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
            subprocess.run(["docker","volume","rm","-f",volume],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
def main():
    ap=argparse.ArgumentParser(description=__doc__,allow_abbrev=False); sub=ap.add_subparsers(dest="command",required=True)
    sub.add_parser("profile",allow_abbrev=False); run=sub.add_parser("run",allow_abbrev=False)
    run.add_argument("--repository",type=Path,required=True); run.add_argument("--commit",required=True)
    a=ap.parse_args(); value=policy() if a.command=="profile" else execute(a.repository,a.commit)
    print(json.dumps(value,sort_keys=True,separators=(",",":")))
if __name__=="__main__":
    try: main()
    except (Denied,OSError,ValueError,KeyError,TypeError,subprocess.SubprocessError) as e:
        print("Rust validation denied: "+(str(e) if isinstance(e,Denied) else type(e).__name__),file=sys.stderr); sys.exit(1)
