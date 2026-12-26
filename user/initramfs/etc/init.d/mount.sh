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
        mkdir -p /dev/shm /var/tmp || return 1
        chmod 1777 /dev/shm /var/tmp || return 1
    fi
}
