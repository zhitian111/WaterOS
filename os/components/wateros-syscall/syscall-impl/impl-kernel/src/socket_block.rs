//! 套接字暂无可订阅的对象队列，阻塞路径按 tick 复查，非阻塞立即 EAGAIN。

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
