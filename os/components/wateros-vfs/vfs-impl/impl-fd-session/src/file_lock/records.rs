//! POSIX 字节区间。调用者持有单个 inode 的 data 锁。
//! 长度零表示一直延伸到文件末尾。重设或撤销某段锁只能裁剪本进程的覆盖区间。
use super::{LockType, ProcessId};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug)]
pub(super) struct PosixLock {
    pub(super) pid : ProcessId,
    pub(super) typ : LockType,
    start : u64,
    len : u64,
}

fn lock_end(start : u64, len : u64) -> u64 {
    if len == 0 {
        u64::MAX
    } else {
        start.saturating_add(len.saturating_sub(1))
    }
}

fn intersection_range(probe_start : u64,
                      probe_len : u64,
                      lock_start : u64,
                      lock_len : u64)
                      -> Option<(u64, u64)> {
    let probe_end = lock_end(probe_start, probe_len);
    let lock_end_pos = lock_end(lock_start, lock_len);
    let start = probe_start.max(lock_start);
    if start > probe_end || start > lock_end_pos {
        return None;
    }
    let end = probe_end.min(lock_end_pos);
    if end == u64::MAX {
        return Some((start, 0));
    }
    Some((start,
          end.saturating_sub(start)
             .saturating_add(1)))
}

fn getlk_conflicts_with_probe(probe_typ : LockType, held : LockType) -> bool {
    match probe_typ {
        LockType::Read => held == LockType::Write,
        LockType::Write => true,
    }
}

/// 在 `locks` 中找与 probe 冲突、且起始字节最靠前的锁，并返回与 probe 的交集区间。
pub(super) fn find_getlk_conflict(locks : &[PosixLock],
                                  pid : ProcessId,
                                  probe_typ : LockType,
                                  probe_start : u64,
                                  probe_len : u64)
                                  -> Option<(PosixLock, u64, u64)> {
    let mut best : Option<(PosixLock, u64, u64)> = None;
    for lock in locks {
        if lock.pid == pid || !getlk_conflicts_with_probe(probe_typ, lock.typ) {
            continue;
        }
        let Some((isect_start, isect_len)) = intersection_range(probe_start,
                                                                probe_len,
                                                                lock.start,
                                                                lock.len)
        else {
            continue;
        };
        if best.as_ref()
               .is_none_or(|(_, best_start, _)| isect_start < *best_start)
        {
            best = Some((*lock, isect_start, isect_len));
        }
    }
    best
}

pub(super) fn unlock(locks : &mut Vec<PosixLock>, pid : ProcessId, start : u64, len : u64) {
    let cut_end = lock_end(start, len);
    let mut kept = Vec::with_capacity(locks.len());
    for lock in locks.drain(..) {
        let end = lock_end(lock.start, lock.len);
        if lock.pid != pid || start > end || cut_end < lock.start {
            kept.push(lock);
            continue;
        }
        if lock.start < start {
            kept.push(PosixLock { len : start - lock.start,
                                  ..lock });
        }
        if cut_end < end {
            let right = cut_end + 1;
            let remaining = if lock.len == 0 { 0 } else { end - cut_end };
            kept.push(PosixLock { start : right,
                                  len : remaining,
                                  ..lock });
        }
    }
    *locks = kept;
}

pub(super) fn lock(locks : &mut Vec<PosixLock>,
                   pid : ProcessId,
                   typ : LockType,
                   start : u64,
                   len : u64) {
    unlock(locks, pid, start, len);
    locks.push(PosixLock { pid,
                           typ,
                           start,
                           len });
}
