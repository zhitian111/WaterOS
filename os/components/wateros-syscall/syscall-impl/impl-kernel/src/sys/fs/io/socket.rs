//! 向已打开的网络套接字写入已从用户态复制的缓冲区。阻塞重试期间保留 SocketRef。

use crate::socket_block::{drive_network_stack, finish_tcp_send, wait_for_socket};
use crate::socket_fd;
use api_v0::ErrNo;
use core::sync::atomic::{AtomicU64, Ordering};
use network::{SocketRef, SocketSendError};

const TCP_BULK_WRITE_YIELD_THRESHOLD : usize = 4096;
const UDP_SMALL_WRITE_YIELD_THRESHOLD : usize = 256;
const UDP_BULK_WRITE_YIELD_INTERVAL : u64 = 4;
static UDP_BULK_WRITE_COUNT : AtomicU64 = AtomicU64::new(0);

pub(super) fn write_tcp_socket_blocking(socket : &SocketRef, buf : &[u8]) -> Result<usize, ErrNo> {
    let nonblocking = socket_fd::is_nonblocking_socket(socket);
    loop {
        let observed = ipc::waitqueue::IO_CHANGES.observe();
        drive_network_stack();
        let snapshot = socket.poll_snapshot()
                             .map_err(|_| ErrNo::ENOTSOCK)?;
        if snapshot.may_send && snapshot.send_capacity > 0 {
            let send_len = buf.len()
                              .min(snapshot.send_capacity);
            match socket.send(&buf[..send_len]) {
                Ok(n) if n > 0 => {
                    finish_tcp_send(socket,
                                    n,
                                    TCP_BULK_WRITE_YIELD_THRESHOLD);
                    return Ok(n);
                }
                Ok(_) => {}
                Err(_) => {
                    return Err(ErrNo::EIO);
                }
            }
        }
        if !snapshot.is_connected {
            return Err(ErrNo::EPIPE);
        }
        wait_for_socket(observed, nonblocking, None)?;
    }
}

pub(super) fn write_udp_socket_blocking(socket : &SocketRef, buf : &[u8]) -> Result<usize, ErrNo> {
    let nonblocking = socket_fd::is_nonblocking_socket(socket);
    loop {
        let observed = ipc::waitqueue::IO_CHANGES.observe();
        drive_network_stack();
        match socket.send(buf) {
            Ok(n) => {
                let should_yield = n <= UDP_SMALL_WRITE_YIELD_THRESHOLD ||
                                   UDP_BULK_WRITE_COUNT.fetch_add(1, Ordering::Relaxed) %
                                   UDP_BULK_WRITE_YIELD_INTERVAL ==
                                   0;
                if should_yield {
                    drive_network_stack();
                    task::yield_now();
                    drive_network_stack();
                }
                return Ok(n);
            }
            Err(SocketSendError::WouldBlock) => {
                wait_for_socket(observed, nonblocking, None)?;
            }
            Err(err) => {
                return Err(crate::sys::net::sendto::socket_send_error_to_errno(err));
            }
        }
    }
}
