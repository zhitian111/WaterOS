//! 唯一 SHM registry 的全局入口。

use spin::Mutex;

use crate::registry::ShmRegistry;

/// `LOCK:` 全局段、key 和地址空间 attachment 索引的唯一锁。
///
/// `SMP:` 仅保护 SHM 元数据和帧回收决定；调用方必须在释放该锁之后再执行 MM 映射、TLB
/// shootdown、调度或其他可能阻塞的操作。
static SHM_REGISTRY: Mutex<ShmRegistry> = Mutex::new(ShmRegistry::new());

/// 返回全局 SHM registry。`shmat` 取得段快照并解锁后才进入 MM 准备映射。
/// MM 选定地址后短暂取锁登记 attachment，解锁后才提交页表。
pub fn registry() -> &'static Mutex<ShmRegistry> {
    &SHM_REGISTRY
}

/// 防止 fork 已复制页表但尚未增加 nattch 时，另一个线程并发 shmdt 回收物理帧。
/// 只在进入与退出时获取注册表锁，不持锁进入 MM。竞争失败由调用者返回 EAGAIN。
#[must_use]
pub struct MappingGuard(usize);

impl MappingGuard {
    /// 多个 fork 可并发复制同一个地址空间。
    pub fn snapshot(handle : usize) -> Option<Self> {
        let mut registry = SHM_REGISTRY.lock();
        let count = registry.changes.entry(handle).or_insert(Some(0)).as_mut()?;
        *count = count.checked_add(1)?;
        Some(Self(handle))
    }

    /// shmat 和 shmdt 在修改 attachment 和页表期间必须始终独占，直到两者都已提交。
    pub fn change(handle : usize) -> Option<Self> {
        let mut registry = SHM_REGISTRY.lock();
        if registry.changes.contains_key(&handle) {
            return None;
        }
        registry.changes.insert(handle, None);
        Some(Self(handle))
    }
}

impl Drop for MappingGuard {
    fn drop(&mut self) {
        let mut registry = SHM_REGISTRY.lock();
        if let Some(Some(count)) = registry.changes.get_mut(&self.0) {
            *count -= 1;
            if *count > 0 { return; }
        }
        registry.changes.remove(&self.0);
    }
}
