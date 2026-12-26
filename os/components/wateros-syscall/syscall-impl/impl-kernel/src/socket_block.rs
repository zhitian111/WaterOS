//! 套接字与多路复用共享变化序号。阻塞时只等待状态发布或原始截止时间。

use api_v0::ErrNo;
use network::{stack, SocketRef};

const TCP_MSS_BYTES : usize = 1460;
const TCP_LOOPBACK_POLL_ROUNDS : usize = 4;

/// 推进协议栈并派发套接字事件。调用前须释放 FD、等待队列及协议栈的锁。
pub(crate) fn drive_network_stack() {
    match platform::timer::now_duration() {
        Ok(now) => {
            let millis = now.as_millis()
                            .min(i64::MAX as u128) as i64;
            stack::poll_at_millis(millis);
        }
        Err(_) => stack::poll(),
    }
    stack::poll_socket_events();
}

fn flush_segmented_loopback_send(socket : &SocketRef, sent : usize) {
    if sent <= TCP_MSS_BYTES ||
       !socket.peer_is_loopback()
              .unwrap_or(false)
    {
        return;
    }
    for _ in 0..TCP_LOOPBACK_POLL_ROUNDS {
        drive_network_stack();
    }
}

/// 分段的本地回送需要额外推进。write 和 sendto 保留各自的批量让出阈值。
pub(crate) fn finish_tcp_send(socket : &SocketRef, sent : usize, yield_threshold : usize) {
    flush_segmented_loopback_send(socket, sent);
    if sent >= yield_threshold {
        drive_network_stack();
        task::yield_now();
        drive_network_stack();
    }
}

/// 观察必须早于本次操作。等待时不能持有套接字或文件表锁。
pub(crate) fn wait_for_socket(observed : ipc::waitqueue::Observation,
                              nonblocking : bool,
                              timeout : Option<u64>)
                              -> Result<(), ErrNo> {
    if nonblocking || timeout == Some(0) {
        return Err(ErrNo::EAGAIN);
    }
    let task_id = task::current_task_id().ok_or(ErrNo::ESRCH)?;
    if ipc::signal::has_interrupting_signal(task_id).unwrap_or(false) ||
       observed.wait(timeout) == task::TaskWaitResult::Interrupted
    {
        return Err(ErrNo::EINTR);
    }
    Ok(())
}
