//! 套接字暂无可订阅的对象队列，阻塞路径按 tick 复查，非阻塞立即 EAGAIN。

use api_v0::ErrNo;

pub(crate) fn socket_blocking_tick(nonblocking : bool, task_id : usize) -> Result<(), ErrNo> {
    if nonblocking {
        return Err(ErrNo::EAGAIN);
    }
    if ipc::waitqueue::sleep_interruptible_for_ticks(task_id, 1) ==
       task::TaskWaitResult::Interrupted
    {
        return Err(ErrNo::EINTR);
    }
    Ok(())
}
