#!/usr/bin/env python3
"""Trusted operator opt-in for one preauthorized same-Run Docker review."""

import argparse
from pathlib import Path
import runpy
import time

COORDINATOR = runpy.run_path(str(Path(__file__).resolve().with_name(
    "coordinate-offline-candidate-docker.py")))
Denied, require = COORDINATOR["Denied"], COORDINATOR["require"]
reconcile, coordinate, command = (COORDINATOR[key] for key in ("reconcile", "coordinate", "command"))
PASSED, CLAIMED, AWAITING = (COORDINATOR[key] for key in ("PASSED", "CLAIMED", "AWAITING"))
AUTO_MAX_WAIT = 300
AUTO_POLL_INTERVAL = 2

def dispatch_fenced(slot):
    # lstat also catches a dangling symlink; any other inspection error
    # propagates and stops automation.
    for name in (COORDINATOR["DISPATCH_RECORD"], "claimed.json"):
        try:
            (slot / name).lstat()
            return True
        except FileNotFoundError:
            continue
    return False


def auto_dispatch(args, worker=reconcile, run=command,
                  now=time.monotonic, sleep=time.sleep):
    """Wait for one operator-selected same-Run review; never retry a launch."""
    require(args.docker_review and args.profile == "browser-evidence" and not args.describe,
            "automatic dispatch requires same-Run browser-evidence review")
    COORDINATOR["HANDOFF"]["private_slot"](args.slot)
    deadline = now() + args.wait_seconds
    while True:
        fenced = dispatch_fenced(args.slot)
        try:
            state = worker(args)
        except Denied:
            # Before a dispatch, a denial can mean an incomplete or revoked
            # authorization. After a fence this is an investigation, not a poll.
            require(not (fenced or dispatch_fenced(args.slot)),
                    "previous dispatch could not be verified; not redispatched")
        else:
            if state == PASSED:
                return
            require(state != CLAIMED and not (fenced or dispatch_fenced(args.slot)),
                    "previous dispatch is unresolved; not redispatched")
            require(AWAITING.fullmatch(state), "unexpected worker status; not dispatched")
            # Recheck both grants inside the existing coordinator. Crucially,
            # no error from this handoff is caught by the readiness poll.
            coordinate(args, worker, run)
            return
        remaining = deadline - now()
        require(remaining > 0, "selected Docker review did not become eligible; not dispatched")
        sleep(min(AUTO_POLL_INTERVAL, remaining))


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    COORDINATOR["add_selection_arguments"](parser)
    parser.add_argument("--wait-seconds", type=int, required=True,
                        help="wait up to 300s between probes; 0 runs one readiness probe")
    parser.set_defaults(docker_review=True, describe=False, profile="browser-evidence")
    args = parser.parse_args()
    if not 0 <= args.wait_seconds <= AUTO_MAX_WAIT:
        parser.error("--wait-seconds must be between 0 and 300")
    try:
        COORDINATOR["validate_paths"](args)
        auto_dispatch(args)
    except Denied as error:
        parser.exit(1, f"{error}\n")
    except (OSError, ValueError):
        parser.exit(1, "automatic dispatch denied; inspect private attempt\n")
    print("same-Run Docker review test passed")


if __name__ == "__main__":
    main()
