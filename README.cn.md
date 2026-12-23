# LunaSeek

[English](README.md) [中文](README.cn.md)

常驻本机程序启动器。全局热键唤起一个居中的搜索窗口，输入几个字符，用键盘选中并启动已安装的程序。交互对齐 PowerToys Run 的程序插件；界面由程序自己绘制，模糊和圆角交给操作系统合成器，不使用 WebView。

## 功能特点

- **热键唤起。** Windows 为 `Alt+Space`，macOS 为 `Ctrl+Option+Space`。再按一次、按 `Esc`，或焦点离开窗口时只隐藏，不退出进程。
- **本机程序搜索。** Windows 索引开始菜单里的 Win32 快捷方式，以及当前用户的主打包应用（UWP / MSIX），没有快捷方式的记事本、画图也能用执行别名搜到。macOS 索引 `/Applications`、`~/Applications`、`/System/Applications` 和 `/System/Library/CoreServices/Applications` 下的 `.app`（含 `Wrapper/*.app`），不进入包内部。
- **中文与模糊匹配。** 显示名、可执行文件名、拼音全拼、拼音首字母都可以搜。查询按空白分词，每个词都要命中同一字段。空查询不列出程序，一次最多 16 条。
- **使用频率排序。** Windows 读取用户协助与功能使用记录，并记下 LunaSeek 自己最近 30 天的成功启动。加分有上限，只拉开几乎同分的结果。
- **启动方式。** `Enter` 或单击以登录用户启动；`Ctrl+Enter` 用当前进程令牌；盾牌按钮走 UAC。`Ctrl+Shift+E` 或行内目录按钮在资源管理器 / Finder 中定位目标。启动失败会重新打开窗口并保留查询。
- **自定义程序。** 搜索框右侧加号或拖放加入可执行文件。与已安装条目指向同一目标时只保留自定义那条。
- **系统外观。** 无边框、置顶、透明窗口。Windows 11 用 Acrylic 和系统圆角，Windows 10 用 Acrylic；macOS 用 Vibrancy；Linux 在没有统一模糊协议时用半透明实色。跟随 Windows 浅色 / 深色主题。
- **离线。** 不发网络请求。图标只留在内存。

- **常驻。** Windows 上默认随登录启动，启动时不弹窗口；再开一次会唤起已有的那个。托盘菜单有「显示 / 开机启动 / 退出」，热键、主题和结果数在 `config.toml` 里改。

尚未接通：macOS 的开机启动、配置文件和菜单栏退出，Linux 全局热键和系统应用索引。Linux 目前可以打开窗口，并搜索用户手动加入的程序。

## 技术栈

| 层 | 选择 |
| --- | --- |
| 语言 | Rust 2021，工具链为 stable |
| 界面 | [Slint](https://slint.dev) 1.18（一份 `app.slint`） |
| 窗口与事件 | winit |
| 绘制 | Skia OpenGL（`renderer-skia-opengl`）。software 渲染器不作为交付配置 |
| 模糊与圆角 | 平台合成器：Windows DWM Acrylic、macOS `NSVisualEffectView`、Linux 半透明实色 |
| 匹配 | `nucleo-matcher` 模糊匹配 |
| 拼音 | `pinyin`，只在建索引时把汉字转成无声调全拼和首字母 |
| Windows API | `windows` crate 0.61（快捷方式、打包应用、热键、托盘、启动） |
| macOS | FSEvents、`RegisterEventHotKey`、`/usr/bin/open` |
| 字体 | 系统 UI 字体。Windows 中文回落到微软雅黑，不把字体打进程序 |

明确不采用 Tauri / Wry、Electron 或系统 WebView。界面一套，窗口所有权在 winit，材质由各平台单独打开。

## 技术架构

依赖只有一条方向：二进制依赖 UI、core 和**当前目标**的 platform crate。core 不依赖 Slint、winit 或 `windows`。交叉编译一个目标时只编译对应平台。

```text
LunaSeek/
├── crates/lunaseek/                  二进制：生命周期、把 core 和 UI 接起来
├── crates/lunaseek-ui/               .slint、视图模型、窗口效果调用点
├── crates/lunaseek-core/             查询、匹配、排序、历史分、索引快照（无 IO）
└── crates/lunaseek-platform/
    ├── windows/                      开始菜单、打包应用、热键、托盘、Acrylic、启动
    ├── macos/                        .app 索引、FSEvents、Vibrancy、热键、启动
    └── linux/                        窗口降级与自定义程序的文件框 / 启动
```

进程常驻。启动时创建透明置顶窗口，再在后台建立索引，然后进入 Slint / winit 事件循环。

| 线程 | 职责 |
| --- | --- |
| UI / winit | 绘制、输入、在已发布快照上查询 |
| Windows 消息 | 全局热键、通知区域图标和右键菜单 |
| `lunaseek-app-index` | 全量扫描、去抖后重扫、合并使用频率 |
| 开始菜单监视（Windows） | 每个开始菜单目录一个线程，阻塞在 `ReadDirectoryChangesW` |
| 图标 | Windows 跟在扫描后解码新程序；macOS 按当前最多 16 条结果按需加载 |

索引器扫完后用一份不可变快照替换当前结果。查询只读这份快照，不等待磁盘。Windows 开始菜单变化约 300 ms 静默后重扫，没有变化时最多 60 秒全量扫一次。macOS 用 FSEvents，500 ms 静默、持续事件最多合并 2 秒，空闲时不轮询；启动先读 `~/Library/Caches/LunaSeek/applications-v1.json`，再后台刷新。

稳定 ID：Win32 为 `win32:` + 目标路径 + 参数；打包应用为 `pkg:` + AUMID；自定义程序为 `custom:` + 路径。同目标的 Win32 快捷方式合并为一条。卸载程序、帮助文档、许可协议和目标已丢失的快捷方式不进入索引。

## 使用方法

需要 Rust stable。Windows 使用 MSVC 目标。Linux 还需要字体与窗口系统开发包（与发布流程相同）：

```bash
sudo apt-get install --no-install-recommends -y \
  pkg-config libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libx11-dev libx11-xcb-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev \
  libxcb-xfixes0-dev libwayland-dev libegl1-mesa-dev libssl-dev
```

运行：

```powershell
cargo run -p lunaseek
```

`cargo run` 会直接打开窗口。先退出正在运行的 LunaSeek，否则只会唤起那一个。调试版不登记开机启动。热键被占用时进程保持运行，并弹出托盘通知。启动时带上初始查询：

```powershell
$env:LUNASEEK_QUERY = "微信"
cargo run -p lunaseek
```

```bash
LUNASEEK_QUERY=Safari cargo run -p lunaseek
```

发布构建：

```powershell
cargo build --release -p lunaseek
```

GitHub Release 会打出 Windows x64 的安装包和便携 zip、macOS Apple Silicon / Intel zip，以及 Linux x64 zip。Windows 包里 `lunaseek.exe` 旁边带着 VC 运行库的 DLL，要放在一起。

键盘：

| 按键 | 作用 |
| --- | --- |
| `Alt+Space`（Windows）/ `Ctrl+Option+Space`（macOS） | 显示或隐藏 |
| `Esc`、失焦 | 隐藏 |
| `Up` / `Down` | 移动选中项，到头不循环 |
| `Enter`、单击 | 以登录用户启动 |
| `Ctrl+Enter` | 用当前进程令牌启动 |
| 盾牌 | 管理员启动（macOS 不支持；打包应用会提示无法提权） |
| `Ctrl+Shift+E`、目录按钮 | 在文件管理器中定位 |

本机文件：

| 平台 | 路径 | 内容 |
| --- | --- | --- |
| Windows | `%ProgramData%\LunaSeek\custom-apps.json` | 自定义程序。旧的 `%LOCALAPPDATA%\LunaSeek\custom-apps.json` 在新文件不存在时复制一次 |
| Windows | `%LOCALAPPDATA%\LunaSeek\config.toml` | 热键、主题、最大结果数、开机启动。首次运行时在登录用户的目录里生成，改完重启 LunaSeek 生效 |
| Windows | `%LOCALAPPDATA%\LunaSeek\launches.txt` | 成功启动记录，每行 `毫秒<TAB>程序 ID`，只保留 30 天 |
| macOS | `~/Library/Application Support/LunaSeek/custom-apps.json` | 自定义程序 |
| macOS | `~/Library/Caches/LunaSeek/applications-v1.json` | 应用索引缓存 |
| Linux | `$XDG_DATA_HOME/lunaseek/custom-apps.json`（默认为 `~/.local/share/lunaseek/`） | 自定义程序 |

测试：

```powershell
cargo test --workspace
```

单元测试不依赖本机装了什么。端到端测试在 Windows Sandbox 里操作真正的程序，分别以登录用户和另一个管理员的身份运行。GitHub 的机器上跑不了，发布前在本机跑：

```powershell
.\tests\sandbox\run.ps1
.\tests\sandbox\run.ps1 -Baseline v1.0.2   # 同时证明这些用例在旧版本上会失败
```

macOS 上还可以跑 `cargo test -p lunaseek --test macos-window`。

## 隐私与合规

LunaSeek 没有遥测、分析、崩溃上报、账户或云同步，也不会发起网络连接。搜索、排序和启动记录都留在本机。

它只在本地读取这些数据，不会外传：

- 系统里已经存在的已安装程序信息：Windows 开始菜单快捷方式和打包应用清单，或 macOS 标准应用目录中的 `.app`。
- 在 Windows 上，系统已有的用户协助和功能使用次数，只用于给结果排序。
- 上面列出的本机文件：自定义程序、LunaSeek 自己的启动记录，以及 macOS 索引缓存。

图标解码后只放在进程内存里，不写磁盘。只有点盾牌按钮时才会提权。关掉搜索窗口只是隐藏，不会上传本次使用。

## 许可证

LunaSeek 自己的源代码以 [MIT 许可证](LICENSE) 发布。Copyright (c) 2026 Tian, Kevin (Jie)。

界面使用 [Slint](https://slint.dev)。Slint 不是 MIT。本桌面程序按 [Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md) 使用它。该许可免费覆盖普通桌面程序，并要求保留下面的署名；不覆盖嵌入式系统。其余依赖保持各自的许可证。

[![Made with Slint](https://github.com/slint-ui/slint/raw/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

更细的范围和取舍见 [docs/需求规格.md](docs/需求规格.md)、[docs/技术设计.md](docs/技术设计.md) 和 [docs/p0-验证.md](docs/p0-验证.md)。
