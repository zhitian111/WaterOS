//! 进程所有权和调度 CPU 的生命周期钩子。句柄为 MM 发布的编号，0 表示无用户空间。

/// 注销用户地址空间。控制块须保留到最后一个 CPU 和在途访问者离开。
pub type DropUserAspaceFn = fn(usize);
/// 调度器在 CPU 开始或停止使用地址空间时调用的通知钩子，用于维护 SMP 活跃 CPU 集。
pub type AspaceCpuHook = fn(usize, base::cpu::CpuId);

/// 地址空间析构回调；注册只应发生在单线程 MM 初始化阶段，运行期重复注册会替换旧实现。
static DROP_USER_ASPACE: spin::Mutex<Option<DropUserAspaceFn>> = spin::Mutex::new(None);
/// 进入地址空间的 CPU 记账回调，与离开回调必须由同一 MM 实现成对注册。
static ASPACE_CPU_ENTER: spin::Mutex<Option<AspaceCpuHook>> = spin::Mutex::new(None);
/// 离开地址空间的 CPU 记账回调；缺失回调时 dummy/单核实现保持无副作用。
static ASPACE_CPU_LEAVE: spin::Mutex<Option<AspaceCpuHook>> = spin::Mutex::new(None);

/// 由 `mm::kernel_mm::init` 注册；未注册时 [`drop_user_aspace_on_task_exit`] 为 no-op。
pub fn register_drop_user_aspace_hook(f: DropUserAspaceFn) {
    *DROP_USER_ASPACE.lock() = Some(f);
}

/// 最后一个进程所有者在 exec、回收或创建回滚时调用，须在进程表锁外执行。
pub fn drop_user_aspace_on_task_exit(aspace_ptr: usize) {
    if aspace_ptr == 0 {
        return;
    }
    let hook = *DROP_USER_ASPACE.lock();
    if let Some(f) = hook {
        f(aspace_ptr);
    }
}

/// 注册调度器用于追踪当前正在使用某地址空间的 CPU 的回调。
/// dummy 或单核 MM 可以不注册；调用期间不得持有会被回调路径再次获取的 MM 锁。
pub fn register_aspace_cpu_hooks(enter: AspaceCpuHook, leave: AspaceCpuHook) {
    *ASPACE_CPU_ENTER.lock() = Some(enter);
    *ASPACE_CPU_LEAVE.lock() = Some(leave);
}

/// 通知指定 CPU 即将使用该地址空间。可在调度锁内执行，不得回调调度器。
pub fn notify_aspace_cpu_enter(aspace_ptr: usize, cpu: base::cpu::CpuId) {
    if aspace_ptr == 0 { return; }
    let hook = *ASPACE_CPU_ENTER.lock();
    if let Some(f) = hook { f(aspace_ptr, cpu); }
}

/// 本 CPU 切栈或 exec 完成后调用。回调可能释放最后一份页表并发起跨核失效，必须在调度锁外执行。
pub fn notify_aspace_cpu_leave(aspace_ptr: usize, cpu: base::cpu::CpuId) {
    if aspace_ptr == 0 { return; }
    let hook = *ASPACE_CPU_LEAVE.lock();
    if let Some(f) = hook { f(aspace_ptr, cpu); }
}

static RELEASE_ATTACHMENTS: spin::Once<fn(usize)> = spin::Once::new();

/// 首次建立外部映射前注册资源释放回调。回调不可再借用该句柄。
pub fn register_address_space_cleanup(cleanup: fn(usize)) {
    RELEASE_ATTACHMENTS.call_once(|| cleanup);
}

/// 仅由 MM 在最后一次访问结束后、拆除页表前调用，调用时不持有任何 MM 锁。
pub fn release_address_space_attachments(handle: usize) {
    if let Some(cleanup) = RELEASE_ATTACHMENTS.get() {
        cleanup(handle);
    }
}
