mount_virtual_filesystems() {
    # Device nodes are supplied by VFS devfs, including the inherited console.
    mount -t proc proc /proc && mount -t sysfs sysfs /sys
}

mount_root() {
    WATEROS_ROOT=memory
    if [ -z "$WATEROS_ROOT_DEVICES" ]; then
        echo "[init] no block device, using memory root"
        return 0
    fi
    for device in $WATEROS_ROOT_DEVICES; do
        if mount -t ext4 "$device" /newroot; then
            WATEROS_DEVICE=$device
            break
        fi
    done
    [ -n "$WATEROS_DEVICE" ] || return 1

    if [ -x /newroot/sbin/init ]; then
        WATEROS_ROOT=disk
        for dir in proc sys; do
            [ -d "/newroot/$dir" ] || mkdir "/newroot/$dir" || return 1
            mount -o move "/$dir" "/newroot/$dir" || return 1
        done
    else
        # Keep the supplied disk intact. Only publish its workload directories.
        WATEROS_ROOT=workload
        for dir in glibc musl root; do
            if [ -d "/newroot/$dir" ]; then
                mkdir -p "/$dir" && mount -o bind "/newroot/$dir" "/$dir" || return 1
            fi
        done
        publish_workload_loaders || return 1
        mkdir -p /dev/shm /var/tmp || return 1
        chmod 1777 /dev/shm /var/tmp || return 1
    fi
}

# Compatibility names live only on the early memory root. Keep the guest disk
# and the WaterOS control scripts in /lib/wateros untouched.
publish_workload_loaders() {
    ln -s /bin/busybox /busybox || return 1
    ln -s lib /lib64 || return 1
    for loader in /glibc/lib/ld-linux-*.so.* /glibc/lib/ld.so.*; do
        [ -f "$loader" ] || continue
        ln -s "$loader" "/lib/${loader##*/}" || return 1
    done
    if [ -f /musl/lib/libc.so ]; then
        machine=$(uname -m) || return 1
        ln -s /musl/lib/libc.so "/lib/ld-musl-$machine.so.1" || return 1
    fi
    return 0
}
