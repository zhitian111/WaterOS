# DesignWare MMC 控制器和 SD 卡协议

[VisionFive 2 板级入口](../../../driver-impl/impl-jh7110-visionfive2/README.md) · [块设备接口](../../block-api/api-v0/README.md)

[mmc.rs](src/mmc.rs) 对寄存器访问做抽象，负责时钟配置、复位、命令和单块 PIO 传输。
调用方提供轮询上限并保证寄存器映射及独占访问。[sd.rs](src/sd.rs) 用 `SdTransport`
完成卡初始化，依据卡类型选择字节或块寻址，将单块传输组合成 `BlockDevice` 的多块读写。

设备转为共享句柄后由设备锁串行访问。长度不是完整块、地址转换溢出或超过已知容量时请求失败。
多块传输逐块进行，中途错误可能已有部分块完成。`flush` 没有额外的内核写回缓冲。

从 `os/` 运行 `make jh7110_check` 验证板级组合。回归应覆盖轮询超时、时钟分频、
两种寻址、末块和越界、卡识别和单块读写。实际写入使用专用测试卡。
