# VisionFive 2 板级驱动

[驱动总览](../../README.md) · [共享初始化状态](../impl-common/src/bringup.rs) · [板级入口](src/lib.rs)

## 启动流程

`MachineDriver::init_after_boot` 首先从 DTB 获取拓扑并保存快照。无法解析拓扑时返回错误。
板级代码优先注册 `/chosen` 指向的串口，找不到时保留早期控制台。记录 PLIC 拓扑不代表已启用中断源。
逐个尝试 [MMC 控制器](src/mmc.rs)，之后探测 GMAC，设备级失败会记录日志并继续。
RTC 通过 `realtime_ns` 独立读取。

## 资源生命周期和验证

板级启动只做一次。控制器初始化要先处理时钟与复位，映射必须覆盖设备寿命。
[DW-MMC 后端](../../driver-block/block-impl/impl-dw-mmc/README.md) 管理命令和 SD 卡协议。
端口、总线宽度和频率选择保留在板级。

从 `os/` 执行 `make jh7110_check` 可检查配置和接口。板上回归需检查 DTB 拓扑、串口收发、
卡识别与已知扇区读取、GMAC 链路和 RTC 时间，写入请使用可丢弃的测试卡。当前阶段只做静态验证。
