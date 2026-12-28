# WaterOS 用户态维护导航

在 `user/` 操作前看 `git status --short` 和相关 diff。仓库根有 `.codegraph/` 时，先用
`codegraph explore "user/tools/userland.py plan_packages build_packages"` 定位调用，再核对实际文件。
构建产物放在 `build/`，保留已有下载、工具链和用户镜像。

## 修改入口

- **新增程序**时，从[包模型](README.md#package-模型)和 [WaterFM](packages/waterfm/package.toml)
  查看依赖声明。运行文件写 `destdir`，只供编译的文件写 `export_dir`。包目录和 `source`
  外的输入要进入 `inputs`。新包声明支持架构后默认进入 `all`，显式选择的包设 `default = false`。
- 修改**下载或补丁**时，参考 [Vim](packages/vim/build.py) 和[下载器](tools/download.py)。
  锁定来源和摘要，补丁放在包内，对隔离工作树应用。下载测试用本地模拟响应，保留许可确认条件。
- 修改**包组合**时，在[共享预设](../configs/presets/)的 `[user].packages` 中维护包名。
  架构与工具链见 [architectures.toml](configs/architectures.toml)。板级联动见 [wos](../docs/tools/wos.md)。
- 修改**早期启动**的 [initramfs](README.md#早期用户空间-initramfs) 时，注意内核单独构建 BusyBox。
  新增打包输入需核对 [内核构建](../os/build.rs) 和 [交付导出](../os/scripts/maintenance/export-to-gitlab.bash)
  的最小源码集合。普通磁盘包不应成为启动归档的依赖。`base-layout` 也会安装
  `initramfs/lib/wateros`，自建盘换根后由 [wateros-console](rootfs/base/etc/init.d/wateros-console)
  分派登录和调试模式。修改该流程后在两种 QEMU 架构上分别验证 `auto`、`shell` 和 `run`。

## 离线验收

在 `user/` 运行 `WOS_OFFLINE=1 make test`。依赖或缓存行为变化时，在
[框架测试](tests/test_package_framework.py) 验证构建顺序、安装结果和缓存失效。
修改下载逻辑时运行 [下载测试](tests/test_download.py)。

已有工具链时，按[离线示例](README.md#来源与离线验证) 将 `PACKAGE` 换成受影响的包，
对其支持的架构分别生成新镜像，检查文件清单和 `e2fsck -fn`。仅有程序或脚本的包需同时选择
`base-layout,busybox` 才能组成可启动镜像。报告中区分宿主测试、镜像构建和实际启动结果。
