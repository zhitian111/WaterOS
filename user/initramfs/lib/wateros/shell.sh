# Explicit shell requests run against the guest root when available.
run_shell() {
    shell=${WATEROS_SHELL:-/bin/sh}
    case "$shell" in */busybox) set -- sh "$@" ;; esac
    if [ "$WATEROS_ROOT" = disk ]; then
        chroot /newroot "$shell" "$@"
    else
        "$shell" "$@"
    fi
}
