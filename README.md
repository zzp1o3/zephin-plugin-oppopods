# OPPO 耳机（Zephin 插件）

- 插件 ID：`com.zephin.oppopods` · 版本：`0.1.0`
- 从 Zephin 安装：在「插件市场 → 社区下载」粘贴 `https://github.com/zzp1o3/zephin-plugin-oppopods`，或下载本仓库 Latest Release 的 `zephin-plugin-oppopods-0.1.0-windows-x64.zip` 离线安装。

OPPO / OnePlus / realme 耳机控制插件：通过经典蓝牙 RFCOMM（Melody 协议）读取电量、佩戴状态、降噪、空间音频、均衡器、双设备连接等功能，并提供独立控制面板。

- 快捷命令：`open_panel`（默认 `Ctrl+Alt+B`）打开控制面板。
- 本插件不创建托盘图标；可通过插件设置页按钮或快捷键打开面板。
- 设置项：型号覆盖、自动连接、连接/断开提示、低电量提醒、低电量阈值、弹窗时长。

## 数据来源与许可

- `data/DeviceModels.json` 与 `data/EqModeNames.json` 的型号能力与均衡器名称数据来自开源项目
  [OppoPodsManager](https://github.com/)（GPL-3.0-or-later），仅作为协议型号配置数据使用；
  本插件为独立 Rust 实现，未直接复制其程序源码，按协议文档重写。
- 插件自身代码许可：MIT。
