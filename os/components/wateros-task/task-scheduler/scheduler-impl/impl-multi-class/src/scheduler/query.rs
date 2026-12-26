//! 只读查询：当前任务/指定任务快照、状态、tick 等。
use super::*;
impl MultiClassScheduler {
    pub fn current_task_id(&self, cpu_id : CpuId) -> Option<TaskId> {
        self.cpu_states[cpu_id.raw()].current_task_id()
    }

    pub fn current_task_snapshot(&self, cpu_id : CpuId) -> Option<TaskSnapshot> {
        let cpu = &self.cpu_states[cpu_id.raw()];
        let mut snapshot = self.registry
                               .task_snapshot(cpu.current_task_id()?);
        // 运行中任务的统计按 CPU 缓存，只有离开 CPU 时才写回 TCB；getrusage 等
        // 观察者必须把任务尚未切换时的实时增量也纳入快照。
        let live_ticks = usize::try_from(cpu.current_runtime_ticks).unwrap_or(usize::MAX);
        snapshot.stats
                .tick_count = snapshot.stats
                                      .tick_count
                                      .saturating_add(live_ticks);
        if CPUState::is_cfs_policy(cpu.current_policy()) {
            snapshot.vruntime = cpu.current_vruntime();
        }
        Some(snapshot)
    }

    pub fn current_aspace(&self, cpu_id : CpuId) -> usize {
        self.cpu_states[cpu_id.raw()].current_aspace()
    }

    /// 观察者取得 ID 后任务可能已被回收。检查和读取都在同一把调度锁内。
    pub fn task_snapshot(&self, task_id : TaskId) -> Result<TaskSnapshot, SchedError> {
        self.task_state(task_id).ok_or(SchedError::NoSuchTask)?;
        Ok(self.registry.task_snapshot(task_id))
    }

    pub fn task_state(&self, task_id : TaskId) -> Option<TaskState> {
        self.registry
            .state(task_id)
    }

    pub fn diagnostic_task_snapshots(&self) -> alloc::vec::Vec<TaskSnapshot> {
        self.registry
            .diagnostic_task_snapshots()
    }

    pub fn has_child(&self, parent_id : TaskId) -> bool {
        self.registry
            .has_child(parent_id)
    }

    pub fn current_tick(&self) -> TaskTick {
        self.wait_queues
            .current_tick()
    }
}
