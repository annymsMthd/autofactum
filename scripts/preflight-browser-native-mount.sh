# Entered from the transient service in a private user/mount namespace.
set -euo pipefail
slot=$1 dist=$2 node=$3 chrome=$4 unit=$5 manager=$6
read -r membership < /proc/self/cgroup
case "$manager" in
    system) test "$membership" = "0::/system.slice/$unit" ;;
    user) test "$membership" = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/$unit" ;;
    *) exit 1 ;;
esac
cg=/sys/fs/cgroup${membership#0::}
for file in cpu.max memory.max memory.swap.max pids.max memory.peak pids.peak pids.events memory.events; do
    if [[ ! -r "$cg/$file" ]]; then
        printf 'native-cgroup-unavailable\n'
        exit 0  # diagnostic only; the host rejects this result
    fi
done
mount -t tmpfs -o size=256m,nosuid,nodev,noexec,mode=1777 tmpfs "$slot/work"
mount -t tmpfs -o size=128m,nosuid,nodev,noexec,mode=1777 tmpfs "$slot/shm"
exec /usr/bin/bwrap --unshare-all --uid 1000 --gid 1000 --cap-drop ALL \
    --die-with-parent --new-session --clearenv --setenv PATH /usr/bin:/bin --setenv LANG C.UTF-8 \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
    --tmpfs /usr/local --remount-ro /usr/local \
    --ro-bind-try /etc/fonts /etc/fonts --ro-bind-try /etc/ld.so.cache /etc/ld.so.cache \
    --proc /proc --dev /dev --bind "$slot/shm" /dev/shm --symlink /work /tmp \
    --ro-bind "$cg" /sys/fs/cgroup --bind "$slot/work" /work \
    --ro-bind "$node" /node --ro-bind "$chrome" /ms-playwright/chromium-1248 \
    --ro-bind "$dist" /dist --ro-bind "$slot/manifest.json" /manifest.json \
    --ro-bind "$slot/probe.sh" /probe.sh --ro-bind "$slot/driver.mjs" /driver.mjs \
    --chdir /work --remount-ro / /bin/bash /probe.sh
