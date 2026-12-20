<h1 align="center">SimpleAdmin</h1>

<p align="center">
  <strong>移远 5G 模块管理后台</strong><br>
  Quectel RGMII Toolkit · Rust
</p>

<p align="center">
  <a href="https://github.com/tcpqueue/quectel-rgmii-toolkit-Rust/releases/latest/download/SimpleAdmin-Setup.exe"><strong>下载 Windows 助手</strong></a>　·　
  <a href="https://github.com/tcpqueue/quectel-rgmii-toolkit-Rust/releases/latest">更新与校验</a><br>
  <a href="#快速安装">快速安装</a>　·　
  <a href="#升级">在线升级</a>　·　
  <a href="#常见问题">常见问题</a>
</p>

[![SimpleAdmin 桌面与手机总览，显示信号、流量、延迟和模块温度](docs/images/showcase.png)](docs/images/overview.png)

**SimpleAdmin 直接运行在模块上。** 安装后，用同一局域网内的手机或电脑浏览器就能查看 4G / 5G 信号、排查掉线、调整频段与拨号设置、收发短信。Windows 电脑无需一直连接。

界面支持中文、English 和深浅色模式。网页资源随程序安装。图中使用模拟数据，点击封面可查看桌面原图。[手机浅色](docs/images/mobile.png) · [手机深色](docs/images/mobile-dark.png) · [更新记录](CHANGELOG.md) · [恩山讨论](https://www.right.com.cn/forum/forum.php?mod=viewthread&tid=8488468&page=1#pid23244161)

## 安装前确认

| 检查项 | 适用范围 |
| --- | --- |
| 有真机安装记录 | **RM520N-EU**，固件 `RM520NEUDAR03A08M4G`。[查看验证范围](docs/validation.md) |
| 设备助手可识别 | RM500Q、RM502Q、RM520N、RM521F、RG500Q、RG502Q、RG520N、RG520F、RG521F。助手能识别型号，具体固件仍需单独验证 |
| 模块环境 | 模块端运行 ARMv7 Linux 程序，安装需要 root ADB、Bash 和可写的 `/tmp`。设备助手会在上传前检查环境 |
| 电脑与连接 | Windows 10 / 11 x64、可传输数据的 USB 连接及对应的[移远驱动](https://www.quectel.com.cn/download-zone) |

> **先保留一条能连回模块的 USB 通道。** 仅安装 WebUI 时，无需切换联网方式。更改 USB 配置、PCIe 网卡驱动或锁定规则可能中断当前连接。

## 快速安装

1. **连接模块。** 运行 [`SimpleAdmin-Setup.exe`](https://github.com/tcpqueue/quectel-rgmii-toolkit-Rust/releases/latest/download/SimpleAdmin-Setup.exe)。它内置 ADB、模块程序和网页，下载后可离线安装。浏览器会自动打开本机设备助手。
2. **确认设备。** 已显示目标 ADB 设备可直接继续。若只看到串口，在 **连接模块** 选择 `Quectel USB AT Port`，点击 **识别**，再按提示检查并开启 ADB。[查看连接图示](docs/windows-assistant.md)
3. **安装后台。** 在 **安装与升级** 确认型号与序列号，设置 Web 账号、Web 密码和系统 root 密码，点击 **安装 / 升级**。等待安装和网页检查完成。
4. **打开管理页。** 点击 **打开管理页面** 可通过 USB 访问。局域网内通常访问 `http://192.168.225.1`，使用自定义端口时请带上端口号。

> 从 v0.4.14 起，首次安装请勾选 **设置 Web 账号和密码**。升级保留已有 Web 凭据，只有主动勾选修改时才会更新系统 root 密码。旧版使用过默认密码的设备，请分别修改 Web 与 root 密码。后台包含 AT 终端和 root 控制台，仅在可信网络中使用，勿将管理端口直接映射到公网。[安全说明](docs/security.md)

<details>
<summary><strong>查看设备助手与首次登录界面</strong></summary>

![Windows 设备助手，确认 ADB 设备并安装管理后台](docs/images/windows-installer.png)

[连接模块](docs/images/windows-prepare.png) · [深色模式](docs/images/windows-installer-dark.png) · [登录界面](docs/images/login.png) · [账号、端口与密码](docs/images/webui-settings.png)

</details>

## 升级

| 当前环境 | 操作 |
| --- | --- |
| Rust v0.4.0 及以上 | **系统设置 → 在线更新 → 检查更新 → 立即更新**。服务重启后重新登录 |
| 更早的 Rust 版、Go 版，或模块无法联网 | 用最新设备助手执行 **安装 / 升级**，无需先卸载。要保留原账号和端口，请关闭对应的修改开关 |

**如何选择发布文件？** Windows 用户只需下载 EXE。离线 ZIP 内含同一个 EXE。若要核对下载，可在文件所在目录用 PowerShell 运行 `Get-FileHash .\SimpleAdmin-Setup.exe -Algorithm SHA256`，与[同一版本](https://github.com/tcpqueue/quectel-rgmii-toolkit-Rust/releases)的 `SHA256SUMS` 对照。

**在线更新如何校验？** 模块先验证 OTA 清单的 Ed25519 签名，再核对安装包大小和 SHA-256。默认通过 `ghfast.top` 访问 GitHub，清空代理可直连。[更新源与校验流程](docs/ota.md)

## 日常使用

| 你想做什么 | 从这里开始 |
| --- | --- |
| 判断网速变慢的原因 | 在总览对照信号、温度、上下行速率和延迟，再查制式、小区切换及断网事件。[监测与事件](docs/monitoring.md) · [流量统计](docs/traffic.md) |
| 选择频段、频点或小区 | 先扫描邻区，再尝试临时锁定。5G 频点锁与 5G 小区锁互斥。[频段与小区](docs/sms-cell-lock.md) · [5G 频点与限制](docs/frequency-lock.md) |
| 调整拨号和局域网 | 在 **拨号与 SIM** 管理 APN、PDP、网络模式和卡槽，在 **网络功能** 设置 IP 透传、USB 网络模式、LAN IP、DNS 代理和 TTL |
| 收发短信、接收恢复通知 | 短信转发与断网恢复通知可分别选择 Server酱、企业微信、钉钉、飞书、Webhook 或本卡短信。[消息通知](docs/notifications.md) · [短信](docs/sms.md) · [兼容性](docs/sms-compatibility.md) |
| 排查模块状态 | 在 **设备信息** 核对型号和固件，在 **AT 终端** 查看执行中、等待中和最近完成的指令 |

[![五分钟趋势，按时间对照信号、温度、上下行速率、延迟与抖动](docs/images/monitoring.png)](docs/monitoring.md)

### 断网是怎么判断的？

总览默认每秒 Ping 一个目标。红色状态表示最近未能确认该目标可达，目标屏蔽 ICMP 也可能造成误判。关闭延迟监测时，总览改看模块的 WWAN 拨号地址，看门狗暂停。

**断网恢复默认关闭。** 启用后，持续失败达到阈值（默认 120 秒）才进入复核。每一步都会读取 `AT+QMAP="WWAN"` 并等待一次新的 Ping。已拨号但 Ping 确实超时，仍可能触发重新注册或重启射频。自动切卡和重启模块还要求确认拨号已断开，这两项默认关闭。[恢复顺序和保护条件](docs/watchdog.md)

<details>
<summary><strong>查看频段、通知和断网恢复设置</strong></summary>

| 频段与频点 | 消息通知 | 断网恢复 |
| --- | --- | --- |
| [![频段与频点选择](docs/images/bands.png)](docs/images/bands.png) | [![短信转发与通知渠道](docs/images/sms-hub.png)](docs/images/sms-hub.png) | [![看门狗的步骤和阈值](docs/images/watchdog.png)](docs/images/watchdog.png) |

</details>

## 常见问题

**设备助手已连接，为什么打开不了模块 IP？**

先用 **打开管理页面** 测试 USB 转发。若能打开，检查模块 LAN 地址、HTTP 端口、电脑网段及 IP 透传设置。若也打不开，执行 **故障诊断 → 查看报告**，按[安装排查表](docs/install-troubleshooting.md)定位问题。

**首页的 CPU 百分比是后台进程的占用吗？**

首页显示整机使用率。Rust 服务串行处理 AT 请求，多个页面共享只读查询，五分钟历史保存在内存中。进程开销需按版本、采样间隔和访问负载单独测量。[资源与存储](docs/resource-optimizations.md) · [历史实测条件](docs/validation.md)

**如何反馈问题？**

在 [Issues](https://github.com/tcpqueue/quectel-rgmii-toolkit-Rust/issues) 附上模块型号、完整固件版本、SimpleAdmin 版本、连接方式、复现步骤和预期结果。断网问题请补充监测目标、失败时长及同期网络事件。公开前遮盖 IMEI、IMSI、ICCID、序列号、IP、MAC、号码、短信内容和凭据。

## 开发与许可

- **预览界面**　Windows 下运行 `windows-test/start.bat`，打开 `http://127.0.0.1:8080`，使用 `admin / admin` 登录模拟模块。
- **构建与测试**　参阅[构建、测试与打包](docs/build.md)。使用 WSL 时，在 Linux 原生文件系统中构建。
- **维护与来源**　本项目由 Monologue & 蓝天科技维护，属社区项目，非移远官方产品。项目源自 [iamromulan / Quectel RGMII Toolkit](https://github.com/iamromulan/quectel-rgmii-toolkit/tree/SDXLEMUR)，功能与前端迁移自 [snjzb 的 Go 版](https://github.com/snjzb/quectel-rgmii-toolkit-Go)，保留其 [MIT 许可与署名](LICENSE)。
- **致谢**　总览早期参考 [Art Design Pro](https://github.com/Daymychen/art-design-pro)。ECharts、Lucide 等见[第三方许可](development/simpleadmin/www/licenses/)。ADB 开启流程参考 ADBUnlockTool v1.33 的配置指令，使用 Rust 独立实现，未分发原工具。设备助手中的移远标识归移远通信所有。
