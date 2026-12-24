# Runs inside the pinned Browser image, with only the verified dist bind.
browser_isolation() {
    check "$(id -u):$(id -g)" "$RUN_AS"
    awk '
        /^Cap(Inh|Prm|Eff|Bnd|Amb):/ { caps++; if ($2 !~ /^0+$/) exit 1 }
        /^NoNewPrivs:/ { n++; if ($2 != 1) exit 1 }
        /^Seccomp:/ { s++; if ($2 != 2) exit 1 }
        END { if (caps!=5 || n!=1 || s!=1) exit 1 }
    ' /proc/self/status
    check "$(ls -A /sys/class/net)" lo
    awk 'NR>1 && ($1!="lo" || $2=="00000000") { exit 1 }' /proc/net/route
    mount_check / ro "" ""
    mount_check /sys/fs/cgroup ro cgroup2 ""
    mount_check /dist ro "" ""
    mount_check /work rw tmpfs "nosuid,nodev,size=${WORK_KIB}k"
    mount_check /dev/shm rw tmpfs "nosuid,nodev,noexec,size=${SHM_KIB}k"
    check "$(stat -f -c '%b %S' /work)" "$((WORK_KIB / 4)) 4096"
    check "$(stat -f -c '%b %S' /dev/shm)" "$((SHM_KIB / 4)) 4096"
    for path in /root/.docker /run/secrets /var/run/docker.sock /run/docker.sock /var/lib/autofactum /etc/autofactum; do
        test ! -e "$path" && test ! -L "$path"
    done
    test -z "${AUTOFACUM_PREFLIGHT_HOST_SENTINEL+x}"
    ! grep -q ' /dist/' /proc/self/mountinfo || return 1
}

ulimit -Sv "$AS_KIB"
ulimit -Hv "$AS_KIB"
limits
browser_isolation
if ! /usr/bin/unshare --user --map-root-user --pid --net --fork /bin/true >/dev/null 2>&1; then
    printf 'browser-namespace-unavailable\n'
    exit 0  # diagnostic only; the host explicitly rejects this result
fi
mkdir -m 700 /work/home
export HOME=/work/home TMPDIR=/work
cd /work
/usr/bin/node --input-type=module -e "$BROWSER_DRIVER" > /work/driver.log 2>&1
limits
browser_isolation
awk '
    /^oom / { n++; if ($2 != 0) exit 1 }
    /^oom_kill / { n++; if ($2 != 0) exit 1 }
    END { if (n != 2) exit 1 }
' /sys/fs/cgroup/memory.events
printf 'memory_peak=%s pids_peak=%s\n' "$(cat /sys/fs/cgroup/memory.peak)" "$(cat /sys/fs/cgroup/pids.peak)"
version=$(cat /work/driver.log)
[[ "$version" =~ ^(Headless)?Chrome/[0-9]+([.][0-9]+){3}$ ]]
printf '%s\nbrowser-rendered-v1\n' "$version"
