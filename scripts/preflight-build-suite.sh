# Trusted functions for the exact pinned offline frontend trial.
archive_digest() {
    tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C "$1" -cf - . |
        sha256sum | cut -d ' ' -f1
}
suite_inputs() {
    check "$(archive_digest /source)" "$SOURCE_HASH" || return 1
    check "$(archive_digest /cache)" "$CACHE_HASH" || return 1
    check "$(sha256sum /source/package-lock.json | cut -d ' ' -f1)" "$LOCK_HASH"
}
frontend_suite() (
    mkdir /work/frontend /work/npm-cache
    cp -a /source/. /work/frontend/
    check "$(archive_digest /work/frontend)" "$SOURCE_HASH"
    ln -s /cache /work/npm-cache/_cacache
    cd /work/frontend
    export PATH=/tool/bin:/usr/bin:/bin NPM_CONFIG_CACHE=/work/npm-cache
    export NPM_CONFIG_USERCONFIG="$HOME/user.npmrc" NPM_CONFIG_GLOBALCONFIG="$HOME/global.npmrc"
    : >"$NPM_CONFIG_USERCONFIG"
    : >"$NPM_CONFIG_GLOBALCONFIG"
    local step remaining=$CAPTURE_BYTES count
    for step in ci format:check lint typecheck test build; do
        # No package-controlled diagnostics cross the sandbox boundary. A pipe
        # and remaining byte budget cap combined diagnostics, even across steps.
        local -a cmd=(npm run "$step")
        if [[ "$step" == ci ]]; then cmd=(npm ci --offline --no-audit --no-fund); fi
        "${cmd[@]}" 2>&1 | head -c "$((remaining + 1))" >/work/step.log
        count=$(stat -c %s /work/step.log)
        ((remaining -= count, remaining >= 0))
    done
    test -s dist/index.html
    # Recheck every tracked file's bytes, mode, and type in the working copy
    # without treating install/build outputs as part of the source tree.
    while IFS= read -r -d '' src; do
        local path="/work/frontend/${src#/source/}"
        test -f "$path" && test ! -L "$path" || exit 1
        check "$(stat -c %a "$path")" "$(stat -c %a "$src")"
        cmp -s "$src" "$path"
    done < <(find /source -type f -print0)
)
suite_metrics() {
    local mem tasks throttled
    mem=$(cat /sys/fs/cgroup/memory.peak)
    tasks=$(cat /sys/fs/cgroup/pids.peak)
    throttled=$(awk '$1=="nr_throttled" {print $2}' /sys/fs/cgroup/cpu.stat)
    [[ "$mem" =~ ^[1-9][0-9]*$ && "$tasks" =~ ^[1-9][0-9]*$ && "$throttled" =~ ^[0-9]+$ ]]
    printf 'memory_peak=%s pids_peak=%s cpu_throttled=%s\n' "$mem" "$tasks" "$throttled"
}
