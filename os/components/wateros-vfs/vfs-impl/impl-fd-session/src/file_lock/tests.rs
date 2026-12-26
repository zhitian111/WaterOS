//! 启动期使用专用 inode 键，不依赖真实用户文件或任务注册表。
use super::*;

pub(crate) fn self_test() {
    let key = InodeKey { mount_id : u64::MAX,
                         inode : u64::MAX };
    let first = ProcessId::from_raw(10);
    let second = ProcessId::from_raw(11);

    // 模拟解除最后一把锁时仍有等待者持有旧状态。后来者必须取得同一份队列。
    let waiting = get_inode_locks(&key);
    assert_eq!(flock_op(&key, first, 1, LOCK_EX),
               Ok(()));
    release_flock_owner(&key, 1);
    let newcomer = get_inode_locks(&key);
    assert!(Arc::ptr_eq(&waiting, &newcomer));
    finish_access(&key, waiting);
    finish_access(&key, newcomer);
    assert!(!LOCK_TABLE.lock()
                       .contains_key(&key));

    // 同一 OFD 可升降级，其它 OFD 的共享锁会阻止升级。
    assert_eq!(flock_op(&key, first, 1, LOCK_SH),
               Ok(()));
    assert_eq!(flock_op(&key, second, 2, LOCK_SH),
               Ok(()));
    assert_eq!(flock_op(&key, first, 1, LOCK_EX | LOCK_NB),
               Err(VfsError::WouldBlock));
    release_flock_owner(&key, 2);
    assert_eq!(flock_op(&key, first, 1, LOCK_EX | LOCK_NB),
               Ok(()));
    release_process_inode_locks(first, &key);
    assert_eq!(flock_op(&key, second, 2, LOCK_SH | LOCK_NB),
               Err(VfsError::WouldBlock));
    release_flock_owner(&key, 1);

    // 从无限长记录锁中间裁掉 [4, 7]，检查两侧保留、空洞可用和最终回收。
    let write = Flock { l_type : F_WRLCK,
                        ..Flock::default() };
    let cut = Flock { l_type : F_UNLCK,
                      l_start : 4,
                      l_len : 4,
                      ..Flock::default() };
    assert_eq!(posix_setlk(&key, first, &write, false),
               Ok(()));
    assert_eq!(posix_setlk(&key, first, &cut, false),
               Ok(()));
    for (start, expected) in [(3, F_WRLCK),
                              (4, F_UNLCK),
                              (7, F_UNLCK),
                              (8, F_WRLCK)]
    {
        let mut probe = Flock { l_start : start,
                                l_len : 1,
                                ..write };
        assert_eq!(posix_getlk(&key, second, &mut probe),
                   Ok(()));
        assert_eq!(probe.l_type, expected);
    }
    release_process_inode_locks(first, &key);
    let mut probe = write;
    assert_eq!(posix_getlk(&key, second, &mut probe),
               Ok(()));
    assert_eq!(probe.l_type, F_UNLCK);
    assert!(!LOCK_TABLE.lock()
                       .contains_key(&key));
}
