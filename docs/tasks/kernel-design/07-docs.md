# 阶段 7 · 本地文档导航与离线检查

## 修复范围

首次扫描包含 `docs/` 中 Git 已跟踪的 Markdown 及本轮新增的内核设计文档，
共 525 篇、717 处本地链接。扫描发现 62 处目标不存在，分布在 10 份文档中。
未跟踪的个人课程资料和演示稿不在扫描范围内。

|原有问题|数量|处理|
|---|---:|---|
|Nano-X 手册中的开发机绝对路径|47|换成仓库相对路径，并指向当前共享的设备映射实现。|
|另一份 Nano-X 记录指向旧的 Sv39 实现|1|指向 [MM 公共实现](../../../os/components/wateros-mm/mm-impl/common/src/user_heap_mmap.rs)。|
|决赛记录中移位的 SMP 协议|2|链接到[归档协议](../known-issues/02-smp-loongarch-validation/history/smp-a-b-first-interface-contract.md)。|
|已删除的阶段计划、设计记录和实现指南|7|标明历史 Git 对象路径，保留当时的用途和判断。|
|性能记录把历史会话 ID 当成文件名|5|保留原会话名称和编号，移除失效跳转。|

历史版本可从仓库根目录使用 `git show` 读取。比如以下命令可查阅当时的决赛任务清单。

```bash
git show f1565f32^:docs/todo/final-test-readiness.md
```

## 检查方法与结果

全目录检查使用 Python 的 `markdown-it-py` 解析 CommonMark 和表格中的行内及引用链接、图片，
并读取页面内 HTML 的 `href` 与 `src`。按文档所在目录解析经 URL 解码的本地路径，
对带片段的链接再核对目标标题。外部 URL 不进行联网检查。
整合后复查了 532 篇文档、787 处本地链接，指向 442 个不同目标。
未发现失效路径，18 处标题锚点均能匹配。初扫后新增的阶段报告也在复查范围内。

[离线检查脚本](../../../os/scripts/maintenance/check_offline_docs.py) 单独覆盖组件 README 与
[离线开发手册](../../offline-development/README.md)。遍历组件时跳过 Cargo 生成的 `target/`，
避免把 `target/package` 中的副本算成源码。用临时目录验证嵌套 crate 仍被扫描，
生成物被跳过，源码内的坏链接仍然报告错误。脚本不依赖上述全目录扫描所用的 Markdown 解析库。

从 `os/` 执行以下命令检查组件文档、围栏和本地路径。`--content-audit` 额外检查调用流程、
生命周期、失败处理与验证说明等关键词，仍需结合源码审阅技术内容。

```bash
python3 scripts/maintenance/check_offline_docs.py
python3 scripts/maintenance/check_offline_docs.py --content-audit
```

两条命令均通过，126 个源 crate 均有对应手册，共检查 150 份 Markdown。
该统计只涵盖组件手册与离线开发文档，与前面的 `docs/` 全目录检查范围不同。
