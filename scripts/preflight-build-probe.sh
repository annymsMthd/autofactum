# Trusted fixture only, passed as the script argument to Bash in the pinned image.
set -euo pipefail
check() { test "$1" = "$2"; }
mount_check() {
    awk -v path="$1" -v mode="$2" -v fs="$3" -v opts="$4" '
        $5 == path {
            n++
            if (index("," $6 ",", "," mode ",") == 0) exit 1
            for (i=7; i<=NF && $i!="-"; i++);
            if (fs != "" && $(i+1) != fs) exit 1
            len = split(opts, requested, ",")
            for (j=1; j<=len; j++)
                if (index("," $6 "," $(i+3) ",", "," requested[j] ",")==0) exit 1
        }
        END { if (n != 1) exit 1 }
    ' /proc/self/mountinfo
}
limits() {
    check "$(cat /proc/self/cgroup)" '0::/'
    check "$(stat -f -c %T /sys/fs/cgroup)" cgroup2fs
    check "$(cat /sys/fs/cgroup/cpu.max)" "$CPU_MAX"
    check "$(cat /sys/fs/cgroup/memory.max)" "$MEMORY"
    check "$(cat /sys/fs/cgroup/memory.swap.max)" "$SWAP"
    check "$(cat /sys/fs/cgroup/pids.max)" "$PIDS"
    check "$(ulimit -Sv):$(ulimit -Hv)" "$AS_KIB:$AS_KIB"
    check "$(ulimit -Sf):$(ulimit -Hf)" "$FSIZE_KIB:$FSIZE_KIB"
    check "$(ulimit -Sn):$(ulimit -Hn)" "$NOFILE:$NOFILE"
    check "$(ulimit -Sc):$(ulimit -Hc)" '0:0'
}
isolation() {
    check "$(id -u):$(id -g)" "$RUN_AS"
    awk '
        /^Cap(Inh|Prm|Eff|Bnd|Amb):/ { caps++; if ($2 !~ /^0+$/) exit 1 }
        /^NoNewPrivs:/ { n++; if ($2 != 1) exit 1 }
        /^Seccomp:/ { s++; if ($2 != 2) exit 1 }
        END { if (caps!=5 || n!=1 || s!=1) exit 1 }
    ' /proc/self/status
    check "$(ls -A /sys/class/net)" lo
    # No external interface or default route; no packet is sent.
    awk 'NR>1 && ($1!="lo" || $2=="00000000") { exit 1 }' /proc/net/route
    mount_check / ro "" ""
    mount_check /sys/fs/cgroup ro cgroup2 ""
    mount_check /tool ro "" ""
    mount_check /source ro "" ""
    mount_check /cache ro "" ""
    mount_check /work rw tmpfs "nosuid,nodev,size=${WORK_KIB}k"
    mount_check /dev/shm rw tmpfs "nosuid,nodev,noexec,size=${SHM_KIB}k"
    check "$(stat -f -c '%b %S' /work)" "$((WORK_KIB / 4)) 4096"
    check "$(stat -f -c '%b %S' /dev/shm)" "$((SHM_KIB / 4)) 4096"
    for path in /root/.docker /run/secrets /var/run/docker.sock /run/docker.sock /var/lib/autofactum /etc/autofactum; do
        test ! -e "$path" && test ! -L "$path" || return 1
    done
    test -z "${AUTOFACUM_PREFLIGHT_HOST_SENTINEL+x}"
    if declare -F suite_inputs >/dev/null; then
        suite_inputs
    else
        check "$(cat /source/fixture)" source
        check "$(cat /cache/fixture)" cache
    fi
}
toolchain() {
    check "$(sha256sum /tool/bin/node | cut -d ' ' -f1)" "$NODE_HASH"
    check "$(sha256sum /tool/lib/node_modules/npm/bin/npm-cli.js | cut -d ' ' -f1)" "$NPM_HASH"
    check "$(tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C /tool -cf - . | sha256sum | cut -d ' ' -f1)" "$DIST_HASH"
}
ulimit -Sv "$AS_KIB"
ulimit -Hv "$AS_KIB"
limits
isolation
toolchain
mkdir /work/home
export HOME=/work/home TMPDIR=/work
check "$(/tool/bin/node --version)" "v$NODE_VERSION"
check "$(/tool/bin/node /tool/lib/node_modules/npm/bin/npm-cli.js --version)" "$NPM_VERSION"
# A throwaway write must work on scratch and not on read-only inputs.
printf fixture >/work/disposable
for path in /tool /source /cache; do
    if (printf fixture >"$path/.preflight-must-not-write") 2>/dev/null; then exit 1; fi
done
if declare -F frontend_suite >/dev/null; then
    frontend_suite
fi
# Exercise namespace cleanup with a descendant still holding scratch open.
bash -c 'exec 3</work/disposable; : >/work/descendant-ready; exec sleep infinity' &
descendant=$!
until test -e /work/descendant-ready; do sleep 0.01; done
kill -0 "$descendant"
check "$(cat /proc/"$descendant"/cgroup)" '0::/'
limits
isolation
toolchain
if [[ "${ARTIFACT_BYTES+x}" ]]; then suite_export; fi
awk '
    /^oom / { n++; if ($2 != 0) exit 1 }
    /^oom_kill / { n++; if ($2 != 0) exit 1 }
    END { if (n != 2) exit 1 }
' /sys/fs/cgroup/memory.events
if declare -F suite_metrics >/dev/null; then
    suite_metrics
fi
printf 'build-preflight-v1\n'
