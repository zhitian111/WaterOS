//! 多个可变对象共享的变化通知。序号只表示需要重查，实际就绪条件始终由对象持有。

use core::sync::atomic::{AtomicU64, Ordering};
use spin::Once;

use super::{TaskTick, TaskWaitResult, WaitQueue};

/// 一个静态事件源最多分配一个调度队列，所有等待者都可以在锁外重扫。
pub struct ChangeEvent {
    name : &'static str,
    queue : Once<WaitQueue>,
    sequence : AtomicU64,
}

/// 一次扫描的起点。消费后应重新观察，不能把同一个序号用于下一次等待。
#[must_use]
pub struct Observation {
    queue : &'static WaitQueue,
    sequence : &'static AtomicU64,
    observed : u64,
}

impl ChangeEvent {
    /// 静态声明不分配内存。首次观察需要已初始化的调度器。
    pub const fn new(name : &'static str) -> Self {
        Self { name, queue : Once::new(), sequence : AtomicU64::new(0) }
    }

    /// 在获取对象锁、扫描或尝试操作之前调用，避免检查与睡眠间丢失通知。
    pub fn observe(&'static self) -> Observation {
        let queue = self.queue.call_once(|| WaitQueue::new_named(self.name));
        // 两端对同一原子的 RMW 有全序。通知在前则本次扫描可见其写入，通知在后
        // 则它通过 acquire 看见已发布的队列，不能因并发首次初始化而跳过唤醒。
        let observed = self.sequence.fetch_add(0, Ordering::AcqRel);
        Observation { queue, sequence : &self.sequence, observed }
    }

    /// 先发布状态并释放对象锁，再唤醒所有观察者。未使用的源不会分配队列。
    pub fn notify(&self) {
        self.sequence.fetch_add(1, Ordering::AcqRel);
        if let Some(queue) = self.queue.get() {
            queue.wake_all();
        }
    }
}

impl Observation {
    /// 已经发生变化时直接返回。其余情况在调度锁内复查序号和信号后挂起。
    /// None 表示无限等待。超时单位为调度 tick，调用者复查原截止时间。
    pub fn wait(self, timeout : Option<TaskTick>) -> TaskWaitResult {
        self.queue.wait_interruptible_while(timeout, || {
            self.sequence.load(Ordering::Acquire) == self.observed
        })
    }
}

/// 跨多个 FD 的 poll、epoll 及套接字重试共用的通知源。允许无关对象导致重查。
pub static IO_CHANGES : ChangeEvent = ChangeEvent::new("io-change");
