//! 基于 smoltcp 的 WaterOS IPv4 协议栈实现。

#![no_std]

extern crate alloc;

mod adapter;
pub mod stack;

#[cfg(feature = "self_test")]
/// 执行网络聚合层的最小自检；仅在启用 `self_test` feature 时编译。
pub fn self_test() {
    use api_v0::{Ipv4Endpoint, NetworkConfig, SocketKind};

    log::info!("[network/impl-smoltcp] self_test begin");
    let config = NetworkConfig { address: [10, 0, 2, 15], prefix_len: 24, gateway: [10, 0, 2, 2] };
    assert_eq!(config.prefix_len, 24);
    assert_eq!(config.address[0], 10);
    assert_ne!(config.address, config.gateway);
    let endpoint = Ipv4Endpoint { address: [127, 0, 0, 1], port: 8080 };
    assert_eq!(endpoint.port, 8080);
    // SocketKind 没有数字 ABI。检查协议栈创建的对象，并在进入 PID 1 前释放。
    match stack::create_tcp_socket() {
        Ok(handle) => {
            assert_eq!(stack::socket_kind(handle), Ok(SocketKind::Tcp));
            stack::socket_close(handle).expect("close TCP self-test socket");
        }
        Err(api_v0::NetworkError::StackUnavailable) => {
            log::info!("[network/impl-smoltcp] no stack available for socket check");
        }
        Err(error) => panic!("create TCP self-test socket: {error:?}"),
    }
    log::info!("[network/impl-smoltcp] configuration and endpoint checks passed");
    log::info!("[network/impl-smoltcp] self_test complete");
}
