# 网络系统调用开发手册

[返回 impl-kernel](../../../README.md) · [network 组件](../../../../../../wateros-network/README.md) ·
[VFS](../../../../../../wateros-vfs/README.md)

本目录负责 Linux socket ABI。IPv4 TCP/UDP 的协议状态属于 `wateros-network`/smoltcp，fd 生命周期属于
VFS；AF_UNIX 目前由 impl-kernel 根目录的 `unix_sock.rs` 维护地址绑定和 VFS handle。

## 文件地图

| 路径 | 职责 |
| --- | --- |
| `address.rs` | IPv4 sockaddr_in 和 socklen_t 的布局与长度校验，缓冲区不足时只写前缀并返回完整长度 |
| `socket.rs` / `socketpair.rs` | family/type/protocol 校验、创建 handle、安装 NONBLOCK/CLOEXEC |
| `bind.rs` / `listen.rs` / `connect.rs` / `accept.rs` | TCP/UDP 状态转换和 AF_UNIX 分流 |
| `sendto.rs` / `recvfrom.rs` | 单缓冲发送接收、阻塞重试、地址编解码 |
| `sendmsg.rs` | iovec、mmsg、flags 和当前 ancillary 子集 |
| `sockname.rs` / `sockopt.rs` / `shutdown.rs` | 查询、option、半关闭 |
| `../../socket_fd.rs` | fd handle 到 `SocketRef`、共享 status flags |
| `../../socket_block.rs` | 非阻塞、信号打断、等待变化及超时重试 |
| `../../unix_sock.rs` | AF_UNIX bound path、accept queue、datagram inbox |

## socket 创建与回滚

```mermaid
flowchart TD
    A[sys_socket] --> B[拆分 base type 与 SOCK_NONBLOCK/CLOEXEC]
    B --> C{family}
    C -->|AF_INET| D[network::stack 创建 TCP/UDP SocketRef]
    C -->|AF_UNIX| E[alloc_unix_socket]
    D --> F[构造含 NONBLOCK 的 VFS 句柄]
    E --> F
    F --> G[install_fd 同时发布描述符与 CLOEXEC]
```

family/type/protocol 的区别对应 `EAFNOSUPPORT/EPROTONOSUPPORT/ESOCKTNOSUPPORT` 等错误，不能统一
返回 `EINVAL` 或创建假 socket。

## 阻塞 I/O 与网络推进

`socket_block.rs::drive_network_stack` 统一读取平台时间和派发事件，`finish_tcp_send` 负责分段回送与让出。
smoltcp 需要 `stack::poll/poll_socket_events` 推进状态。connect/accept/send/recv/poll 在每次条件检查前后
驱动网络栈。不可完成时 NONBLOCK 返回 `EAGAIN/EINPROGRESS`。阻塞操作在尝试之前取得
`IO_CHANGES` 序号，随后在锁外通过 `wait_for_socket` 可中断等待。connect 与 recvmsg
按剩余预算而非重试次数判断超时。recvmmsg 保留最初的单调时钟截止时间。
任何 socket/stack 锁必须在睡眠和用户复制前释放。

接收是消费型操作：使用 handle read lease 或等价 reservation，复制失败不能丢 datagram/stream 数据。
发送大缓冲分段，避免用户长度直接形成同尺寸内核分配；返回部分发送时保留已经成功的字节数。

## AF_UNIX 特有生命周期

`UnixSocketHandle` 持有端点。通过 VFS 取得一次端点引用后，阻塞期间不会因 fd 复用改用其他对象。
`BOUND` 仅保存 pathname/abstract 地址、accept 队列与数据报收件箱。最后一份引用释放时撤销地址绑定，
离开地址表锁后再关闭收件箱。

新增 SCM_RIGHTS 等功能时，消息必须持有被传递 handle 的引用，并在接收成功时原子安装 fd；复制失败、
队列删除和接收进程退出都要释放引用，不能只传递整数 fd。

## 地址和 option

sockaddr 读取先验证最小长度和 family，再复制完整已知结构；输出遵循用户提供的 addrlen，回写实际长度。
socket option 的 level/optname/长度三者共同决定错误。status flag 属于共享 OFD，CLOEXEC 属于 fd 槽位。

## 当前边界与回归

当前重点是 QEMU IPv4 与本地 AF_UNIX；IPv6、raw/netlink/packet socket、完整 ancillary data、零拷贝和
复杂 TCP option 未实现。回归至少覆盖 TCP/UDP loopback、非阻塞 connect、accept4 flag、半关闭、poll/
epoll readiness、datagram 边界、AF_UNIX pathname unlink/close、socketpair fork 和坏用户地址回滚。
