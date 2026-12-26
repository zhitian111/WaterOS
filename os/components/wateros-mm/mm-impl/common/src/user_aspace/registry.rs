//! 非零句柄只发布一次。进程释放最后一个所有权时关闭入口，最后一个运行 CPU
//! 离开后摘表。已经借到的 Arc 可以完成访问，摘表返回的引用必须在锁外释放。

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::any::Any;
use core::sync::atomic::{AtomicUsize, Ordering};

/// 独立于表锁分配编号，允许调用方先构造好控制块再发布。编号耗尽时拒绝复用。
pub(super) struct HandleSequence(AtomicUsize);

impl HandleSequence {
    pub(super) const fn new() -> Self { Self(AtomicUsize::new(0)) }

    pub(super) fn next(&self) -> Option<usize> {
        self.0
            .fetch_update(Ordering::Relaxed,
                          Ordering::Relaxed,
                          |id| id.checked_add(1))
            .ok()
            .map(|id| id + 1)
    }
}

/// 普通访问仅借用这一层。回收方在表锁外取走页表，已经进入闭包的访问先完成，
/// 只借到槽位但尚未入锁的访问可能得到 None。最后一个读者最多释放一个空槽。
pub(super) struct SpaceSlot<T>(spin::Mutex<Option<T>>);

impl<T> SpaceSlot<T> {
    pub(super) fn new(space : T) -> Self { Self(spin::Mutex::new(Some(space))) }

    pub(super) fn access<R>(&self, f : impl FnOnce(&mut T) -> R) -> Option<R> {
        self.0
            .lock()
            .as_mut()
            .map(f)
    }

    pub(super) fn take(&self) -> Option<T> { self.0.lock().take() }
}

struct Entry {
    // 两个后端共享一张表。解析时用类型标识验证页表后端，不能把编号强转为指针。
    cell : Arc<dyn Any + Send + Sync>,
    active : u64,
    retired : bool,
}

pub(super) struct Registry(BTreeMap<usize, Entry>);

impl Registry {
    pub(super) const fn new() -> Self { Self(BTreeMap::new()) }

    pub(super) fn publish<T : Any + Send + Sync>(&mut self, id : usize, cell : Arc<T>) {
        let old = self.0
                      .insert(id, Entry { cell,
                                          active : 0,
                                          retired : false });
        assert!(old.is_none(),
                "MM address-space handle published twice");
    }

    pub(super) fn acquire<T : Any + Send + Sync>(&self, id : usize) -> Option<Arc<T>> {
        let entry = self.0.get(&id)?;
        if entry.retired {
            return None;
        }
        entry.cell
             .clone()
             .downcast()
             .ok()
    }

    /// 启用与注销必须在同一把锁下决定。CPU 的使用期覆盖整个调度时段。
    pub(super) fn enter<T : Any + Send + Sync>(&mut self, id : usize, bit : u64) -> Option<Arc<T>> {
        let entry = self.0
                        .get_mut(&id)?;
        if entry.retired {
            return None;
        }
        let cell = entry.cell
                        .clone()
                        .downcast()
                        .ok()?;
        entry.active |= bit;
        Some(cell)
    }

    pub(super) fn leave<T : Any + Send + Sync>(&mut self, id : usize, bit : u64) -> Option<Arc<T>> {
        let entry = self.0
                        .get_mut(&id)?;
        if !entry.cell.is::<T>() {
            return None;
        }
        entry.active &= !bit;
        self.take_retired(id)
    }

    pub(super) fn retire<T : Any + Send + Sync>(&mut self, id : usize) -> Option<Arc<T>> {
        let entry = self.0
                        .get_mut(&id)?;
        if !entry.cell.is::<T>() {
            return None;
        }
        entry.retired = true;
        self.take_retired(id)
    }

    fn take_retired<T : Any + Send + Sync>(&mut self, id : usize) -> Option<Arc<T>> {
        let entry = self.0.get(&id)?;
        if !entry.retired || entry.active != 0 {
            return None;
        }
        self.0
            .remove(&id)?
            .cell
            .downcast()
            .ok()
    }

    #[allow(dead_code)]
    pub(super) fn len(&self) -> usize { self.0.len() }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::sync::{Barrier, Mutex};
    use std::thread;

    #[test]
    fn stale_handles_do_not_alias_or_wrap() {
        let ids = HandleSequence::new();
        let mut table = Registry::new();
        let mut stale = 0;
        for value in 0..1024usize {
            let id = ids.next().unwrap();
            let cell = Arc::new(value);
            let weak = Arc::downgrade(&cell);
            table.publish(id, cell);
            assert!(table.acquire::<usize>(stale)
                         .is_none());
            assert!(table.acquire::<u8>(id)
                         .is_none());
            assert!(table.retire::<u8>(id)
                         .is_none());
            assert_eq!(*table.acquire::<usize>(id)
                             .unwrap(),
                       value);
            drop(table.retire::<usize>(id)
                      .unwrap());
            assert!(weak.upgrade()
                        .is_none());
            assert!(table.retire::<usize>(id)
                         .is_none());
            assert_eq!(table.len(), 0);
            stale = id;
        }
        let ids = HandleSequence(AtomicUsize::new(usize::MAX - 1));
        assert_eq!(ids.next(), Some(usize::MAX));
        assert_eq!(ids.next(), None);
        assert_eq!(ids.next(), None);
    }

    #[test]
    fn retirement_waits_for_every_cpu() {
        let mut table = Registry::new();
        let cell = Arc::new(9usize);
        let weak = Arc::downgrade(&cell);
        table.publish(1, cell);
        drop(table.enter::<usize>(1, 1)
                  .unwrap());
        drop(table.enter::<usize>(1, 2)
                  .unwrap());
        assert!(table.retire::<usize>(1)
                     .is_none());
        assert!(table.acquire::<usize>(1)
                     .is_none());
        assert!(table.enter::<usize>(1, 4)
                     .is_none());
        assert!(table.leave::<usize>(1, 1)
                     .is_none());
        assert!(table.leave::<usize>(1, 1)
                     .is_none());
        assert!(table.leave::<u8>(1, 2)
                     .is_none());
        assert_eq!(table.len(), 1);
        assert!(weak.upgrade()
                    .is_some());
        drop(table.leave::<usize>(1, 2)
                  .unwrap());
        assert_eq!(table.len(), 0);
        assert!(weak.upgrade()
                    .is_none());
    }

    #[test]
    fn ordinary_reader_finishes_before_teardown_but_cannot_inherit_it() {
        struct Owner(Arc<SpaceSlot<usize>>);
        let mut table = Registry::new();
        table.publish(1,
                      Arc::new(Owner(Arc::new(SpaceSlot::new(41)))));
        let reader = table.acquire::<Owner>(1)
                          .unwrap()
                          .0
                          .clone();
        let entered = Barrier::new(2);
        let retired = Barrier::new(2);
        thread::scope(|scope| {
            scope.spawn(|| {
                     let result = reader.access(|space| {
                                            entered.wait();
                                            retired.wait();
                                            *space += 1;
                                        });
                     assert_eq!(result, Some(()));
                 });
            entered.wait();
            let owner = table.retire::<Owner>(1)
                             .unwrap();
            // 读者只持有内层槽位，外层控制块完全归注销方。
            assert_eq!(Arc::strong_count(&owner), 1);
            retired.wait();
            assert_eq!(owner.0.take(), Some(42));
        });
        assert_eq!(reader.access(|space| *space), None);
    }

    #[test]
    fn flushing_writer_outlives_unpublish_and_final_cpu() {
        let table = Mutex::new(Registry::new());
        let barrier = Barrier::new(2);
        let cell = Arc::new(42usize);
        let weak = Arc::downgrade(&cell);
        table.lock()
             .unwrap()
             .publish(1, cell);
        drop(table.lock()
                  .unwrap()
                  .enter::<usize>(1, 1)
                  .unwrap());
        thread::scope(|scope| {
            scope.spawn(|| {
                     let pinned = table.lock()
                                       .unwrap()
                                       .acquire::<usize>(1)
                                       .unwrap();
                     barrier.wait();
                     barrier.wait();
                     assert_eq!(*pinned, 42);
                 });
            barrier.wait();
            assert!(table.lock()
                         .unwrap()
                         .retire::<usize>(1)
                         .is_none());
            let last = table.lock()
                            .unwrap()
                            .leave::<usize>(1, 1)
                            .unwrap();
            drop(last);
            assert_eq!(table.lock()
                            .unwrap()
                            .len(),
                       0);
            assert!(table.lock()
                         .unwrap()
                         .acquire::<usize>(1)
                         .is_none());
            assert!(weak.upgrade()
                        .is_some());
            barrier.wait();
        });
        assert!(weak.upgrade()
                    .is_none());
    }
}
