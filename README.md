# PrinterRelay · 极简双端 Rust 远程打印中转与队列助手（Windows & macOS）

面向**“电脑直连不了局域网打印机，但本地 Linux 可达打印机”**场景的极简零配置方案：

- **Linux 端（`crates/relay-server`）**：单个 **~843 KB** 静态 Rust 二进制，常驻内存 **< 1 MB**；**零 Docker、零 CUPS、零 LibreOffice、零 Web 后台、零数据库**，仅开 1 个 TCP 端口做 Token 鉴权 + 方案 B 出站源 IP 绑定透传。
- **桌面端（`desktop/` · Tauri v2 · 支持 Windows & macOS）**：**免登录**开箱即用：
  - 本机原生 `Ctrl+P` / `⌘+P` 打印任何 **WPS（`.wps`/`.et`/`.dps`）、Word/Excel、CAD、电子发票 PDF**，由本机原厂软件渲染，**100% 零跑版**；
  - **实时物理打印机看板**：监测 `Brother DCP-7195DW` 是否**空闲 / 休眠 / 正在打印 / 正在扫描 / 正在复印 / 缺纸 / 卡纸**，显示墨粉与硒鼓寿命，系统托盘 4 色动态状态灯；
  - **实时打印队列与等待管理**：Windows 直连原生 Win32 Print Spooler API，macOS 直连原生 CUPS，支持查看每个排队文档、**暂停 / 继续 / 取消任务**、**一键暂停队列防混纸**、**他人占用时自动暂缓出队**、**传输中紧急断流**与**空闲桌面通知**；
  - **一键傻瓜配置**：Windows 安装包内置 Brother 官方签名原厂驱动并自动静默装好打印机；macOS 一键自动配置本地 CUPS `socket://127.0.0.1:19100` 打印机；均支持预置 `defaults.toml` 实现零配置分发。

---

## 仓库结构

```text
printerControl/
├── Cargo.toml                        # 服务端 Workspace（crates/protocol + crates/relay-server）
├── crates/
│   ├── protocol/                     # 极简单端口协议 PCR1（打印 0x01 / 状态页 0x02 / 心跳 0x03 / 遥测 0x04）
│   └── relay-server/                 # Linux 极简中转器（支持 TcpSocket 显式绑定出站源 IP）
├── desktop/                          # Windows / macOS Tauri v2 免登录桌面客户端（Rust + React + Ant Design）
│   ├── src/                          # 极简主界面：实时状态看板 / 打印队列管理 / 打印记录 / 状态与一键修复
│   └── src-tauri/
│       ├── tauri.conf.json           # 公共配置
│       ├── tauri.windows.conf.json   # Windows 专属（NSIS 中文安装包、自动装驱动钩子、内置原厂驱动）
│       ├── tauri.macos.conf.json     # macOS 专属（轻量 .dmg，不含 Windows 驱动）
│       ├── resources/                # defaults.toml（预置连接参数）、setup-printer.ps1、driver/（Windows）
│       └── src/                      # 19100/18080 转发、Win32/CUPS 队列控制、Brother HTML 解析、4 色托盘
├── deploy/
│   ├── relay.example.toml            # Linux 中转器配置模板
│   ├── printer-relay.service         # systemd 服务模板（自动挂载 192.168.0.252 辅助 IP + 启动中转）
│   └── build-linux-binary.sh         # 借助临时 rust:alpine 容器产出 Linux 静态单二进制
└── .github/workflows/
    └── build-desktop.yml             # 云端自动构建 macOS (Apple Silicon + Intel) .dmg 工作流
```

---

## 一、部署本地 Linux 极简中转器（不改动打印机设置）

针对实测的网络拓扑（Linux 网卡 `enp4s0` 为 `192.168.1.168/23`，打印机 `Brother DCP-7195DW` 固定在 `192.168.0.221` 但网关填了不存在的 `192.168.0.1`），中转器通过**方案 B**在宿主机网卡附加一个不冲突的 `192.168.0.x` 辅助 IP，并由中转进程显式 `bind(192.168.0.252)` 连接打印机，**完全不碰打印机配置、也不修改宿主机主 IP 和路由表**。

```bash
# 1. 编译安装单二进制（宿主机无需安装 Rust，运行时无需 Docker）
bash deploy/build-linux-binary.sh
sudo install -m 755 deploy/printer-relay-server-linux-x86_64 /usr/local/bin/printer-relay-server

# 2. 写入配置（务必修改 token）
sudo cp deploy/relay.example.toml /etc/printer-relay.toml
sudo chmod 600 /etc/printer-relay.toml
sudo vim /etc/printer-relay.toml

# 3. 启用 systemd 服务（自动挂载并清理 192.168.0.252/23 辅助 IP）
sudo cp deploy/printer-relay.service /etc/systemd/system/printer-relay.service
sudo systemctl daemon-reload
sudo systemctl enable --now printer-relay.service
```

---

## 二、Windows 桌面端打包与零配置使用

1. 如需打预置中转参数的内部安装包，先复制并编辑 `desktop/src-tauri/resources/defaults.example.toml` 为 `defaults.toml`（填入 Linux IP 与 Token），并将 Brother 官方精简 INF 驱动放进 `desktop/src-tauri/resources/driver/`；
2. 打包命令：
   ```powershell
   cd desktop
   npm install
   npm run tauri build
   ```
3. 产物 `desktop/src-tauri/target/release/bundle/nsis/PrinterRelay_0.1.0_x64-setup.exe` 发给同事双击一路“下一步”即可全自动装好驱动、关闭 SNMP 的 `127.0.0.1:19100` 端口与打印机 **`Brother DCP-7195DW (远程)`**，打开软件免登录即刻可用。

---

## 三、macOS 桌面端打包与使用

### 1. 构建 macOS `.dmg`（二选一）

- **方式 A（在 Mac 电脑本地构建，支持 M 系列 & Intel）**：
  ```bash
  # 可选：放入预置的 Linux IP 与 Token
  cp desktop/src-tauri/resources/defaults.example.toml desktop/src-tauri/resources/defaults.toml
  vim desktop/src-tauri/resources/defaults.toml

  cd desktop
  npm install
  npm run tauri build
  # 产物：desktop/src-tauri/target/release/bundle/dmg/PrinterRelay_0.1.0_*.dmg
  ```
- **方式 B（无 Mac 时使用 GitHub Actions 云端免费构建）**：
  1. 推送仓库至 GitHub，在仓库 Settings → Secrets 中新建 `RELAY_DEFAULTS_TOML`（填入 `defaults.toml` 内容）；
  2. 在 Actions 中手动运行 **Build Desktop Installers (macOS)**，即可直接下载 Apple Silicon 与 Intel 两版 `.dmg`（仅 ~5 MB，自动排除 Windows 驱动）。

### 2. Mac 首次使用步骤

1. 打开 `.dmg` 将 `PrinterRelay.app` 拖入「应用程序」；
2. 若因未做苹果付费公证导致首次打不开，在终端执行一次放行命令即可：
   ```bash
   xattr -cr /Applications/PrinterRelay.app
   ```
3. 打开 **PrinterRelay**（若已预置 `defaults.toml` 将自动绿灯连上 Linux），点击顶部提示条中的 **「一键自动安装打印机」**（自动优先使用已装 Brother 驱动，否则直接绑定 macOS 内置 Generic PCL 驱动到 `socket://127.0.0.1:19100`，必要时弹 Touch ID/密码授权）；
4. 此后在任意软件中按 **`⌘+P`** 选择 **`Brother DCP-7195DW (远程)`** 即可打印！*(若需在 Mac 上使用 Brother 原厂完整双面/省墨选项，装完 Brother macOS 官方打印驱动后再点一次「一键安装 / 修复打印机」即可自动切换。)*

---

## 四、测试命令

```powershell
# 协议与 Linux 中转器集成测试
cargo test --workspace

# 桌面端跨平台单元测试（含 Brother HTML 状态解析 + macOS CUPS lpq/lpstat 解析）
cargo test --manifest-path desktop/src-tauri/Cargo.toml

# 前端类型检查与构建
cd desktop; npm run build
```
