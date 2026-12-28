# WaterOS 标准操作流程

[项目首页](../../README.md) · [文档总览](../README.md) · [wos 构建与运行](../tools/wos.md) · [工具总览](../tools/README.md)

在仓库根目录运行 `./wos` 打开菜单。复现 CI 时加 `--no-local` 忽略本地配置，
用 `--dry-run` 预览实际命令，例如 `./wos --no-local test qemu --board qemu-rv --dry-run`。

- [准备并离线执行宿主测试](./host-tests.md)，分别用 `./wos test host` 和 `./wos test user`。
- [运行内核接口回归](./kernel-design.md)，用 `./wos test qemu` 选择用户态用例。
- [验证 initramfs、换根和比赛队列](./initramfs.md)，用 `./wos test boot`。
- [复现卡死并保存现场](./debugging.md)，用 `./wos debug` 自动采样。
- [分析性能热点](./pc-hot.md)，比较 PC-hot 与 wait-hot 采样结果。

在 QEMU 平台，`./wos test` 依次运行 `host`、`user`、`qemu` 和 `boot`，后两者共用一次内核构建。
所有涉及 QEMU 磁盘写入的流程都要使用快照、overlay 或镜像副本。日志、报告和插件构建物不提交到仓库。
