#!/usr/bin/env python3
"""Complete one preauthorized offline Docker test through the worker and operator."""

import argparse
import os
from pathlib import Path
import re
import runpy
import sys

HERE = Path(__file__).resolve().parent
ADAPTER = HERE / "run-offline-candidate-docker.py"
HANDOFF = runpy.run_path(str(ADAPTER))
command = HANDOFF["A"]["P"]["command"]
Denied, require = HANDOFF["Denied"], HANDOFF["require"]
PASSED = b"isolated-docker-v1 passed\n"
CLAIMED = b"isolated-docker-v1 claimed\n"
WORKER_TIMEOUT = 60
# Includes Build and Browser attach deadlines, inspections, hashing and cleanup.
ADAPTER_TIMEOUT = 360
DISPATCH_RECORD = "coordinator-dispatch.json"
AWAITING = re.compile(rb"isolated-docker-v1 awaiting ([a-f0-9]{64})\n")
ENV = {"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1",
       "GIT_CONFIG_GLOBAL": "/dev/null", "LANG": "C.UTF-8"}

# Runs only in the worker child, before exec. No daemon descriptors are inherited
# and even ambient group membership cannot open the local Unix Docker socket.
# Fail closed if Linux seccomp/libseccomp is unavailable. PostgreSQL must use TCP.
WITHOUT_UNIX_SOCKETS = """
import ctypes as c, errno, os, socket, sys

class Compare(c.Structure):
    _fields_ = [('arg', c.c_uint), ('op', c.c_int),
                ('datum_a', c.c_uint64), ('datum_b', c.c_uint64)]

lib = c.CDLL('libseccomp.so.2')
lib.seccomp_init.argtypes = [c.c_uint32]
lib.seccomp_init.restype = c.c_void_p
lib.seccomp_syscall_resolve_name.argtypes = [c.c_char_p]
lib.seccomp_rule_add_array.argtypes = [c.c_void_p, c.c_uint32, c.c_int,
                                     c.c_uint, c.POINTER(Compare)]
lib.seccomp_load.argtypes = [c.c_void_p]
ctx = lib.seccomp_init(0x7fff0000)  # SCMP_ACT_ALLOW
deny = 0x00050000 | errno.EACCES   # SCMP_ACT_ERRNO
number = lib.seccomp_syscall_resolve_name(b'socket')
unix = Compare(0, 4, socket.AF_UNIX, 0)  # SCMP_CMP_EQ on the domain argument
if (not ctx or number < 0 or
        lib.seccomp_rule_add_array(ctx, deny, number, 1, c.byref(unix)) != 0 or
        lib.seccomp_load(ctx) != 0):
    sys.exit(1)
# Confirm the active rule before running the trusted binary.
try:
    socket.socket(socket.AF_UNIX)
except OSError as exc:
    if exc.errno != errno.EACCES:
        raise
else:
    sys.exit(1)
os.execv(sys.argv[1], sys.argv[1:])
"""


def reconcile(args):
    try:
        env = dict(ENV, DATABASE_URL=os.environ["DATABASE_URL"],
                   AUTOFACUM_CANDIDATE_ROOT=str(args.candidate_root))
        if args.profile == "browser-evidence":
            for key in ("AUTOFACUM_CANDIDATE_EVIDENCE_ROOT", "AUTOFACUM_EVIDENCE_TESSERACT",
                        "AUTOFACUM_EVIDENCE_TESSDATA"):
                env[key] = os.environ[key]
        return command(
            ("/usr/bin/python3", "-I", "-c", WITHOUT_UNIX_SOCKETS, str(args.worker),
             ("--describe-mixed-validation" if args.profile == "rust-sql-v1" else
              "--describe-docker-review") if getattr(args, "describe", False) else
             "--reconcile-docker-review" if getattr(args, "docker_review", False) else
             "--reconcile-isolated-docker", "--status-v1",
             args.run, str(args.slot), args.grant, args.profile),
            WORKER_TIMEOUT, 4096,
            env,
        )
    except (Denied, OSError, KeyError):
        raise Denied("worker reconciliation denied, failed or timed out") from None


def coordinate(args, worker=reconcile, run=command):
    HANDOFF["private_slot"](args.slot)
    state = worker(args)
    if state == PASSED:
        return  # exact durable recovery; never dispatch
    require(state != CLAIMED, "existing claim is pending or interrupted; not redispatched")
    awaiting = AWAITING.fullmatch(state)
    require(awaiting, "unexpected worker status; not dispatched")
    receipt = args.candidate_root / "staging" / awaiting[1].decode() / "published/receipt.json"
    # Fence even a crash before the adapter creates its own claim. Never clear
    # this marker in automation. The adapter still owns the authoritative claim.
    try:
        HANDOFF["install"](args.slot, DISPATCH_RECORD,
                           {"version": 1, "run": args.run, "grant": args.grant,
                            "profile": args.profile})
    except FileExistsError:
        raise Denied("previous dispatch is unresolved; not redispatched") from None
    try:
        mixed = args.profile == "rust-sql-v1"
        inputs = ("--trusted-checkout", str(args.trusted_checkout)) if mixed else (
            "--node-distribution", str(args.node_distribution), "--cache-seed", str(args.cache_seed))
        run(("/usr/bin/python3", "-I", str(ADAPTER), "--slot", str(args.slot),
             "--receipt", str(receipt), *inputs),
            1980 if mixed else ADAPTER_TIMEOUT, 4096, ENV)
    except (Denied, OSError):
        # If the adapter published a matching failure, the worker records it.
        # Never accept success on this path, even if a result became durable.
        try:
            worker(args)
        except Denied:
            pass
        raise Denied("operator did not complete cleanly; inspect private attempt and cleanup") from None
    require(worker(args) == PASSED,
            "operator exited but worker has no verified durable pass; not redispatched")


def add_selection_arguments(parser):
    for name in ("worker", "candidate-root", "slot", "node-distribution", "cache-seed", "trusted-checkout"):
        parser.add_argument("--" + name, type=Path,
                            required=name in ("worker", "candidate-root", "slot"))
    parser.add_argument("--run", required=True)
    parser.add_argument("--grant", required=True)


def validate_paths(args):
    inputs = (args.trusted_checkout,) if args.profile == "rust-sql-v1" else (
        args.node_distribution, args.cache_seed)
    for path in (args.worker, args.candidate_root, args.slot, *inputs):
        require(path is not None and path.is_absolute(), "expected absolute trusted paths")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    add_selection_arguments(parser)
    parser.add_argument("--profile", choices=("build", "browser", "browser-evidence", "rust-sql-v1"), required=True)
    parser.add_argument("--docker-review", action="store_true")
    parser.add_argument("--describe", action="store_true")
    args = parser.parse_args()
    if args.describe and not args.docker_review and args.profile != "rust-sql-v1":
        parser.error("--describe requires --docker-review or rust-sql-v1")
    if args.docker_review and args.profile != "browser-evidence":
        parser.error("--docker-review requires browser-evidence")
    try:
        validate_paths(args)
        if args.describe:
            HANDOFF["private_slot"](args.slot)
            sys.stdout.buffer.write(reconcile(args))
            return
        coordinate(args)
    except Denied as error:
        parser.exit(1, f"{error}\n")
    except (OSError, ValueError):
        parser.exit(1, "offline coordination denied; inspect private attempt\n")
    print("same-Run Docker review test passed" if args.docker_review else
          "isolated test node passed (offline only)")


if __name__ == "__main__":
    main()
