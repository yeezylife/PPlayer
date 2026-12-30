<div align="center">

<img src="assets/branding/kiseki-icon-rounded.svg" width="76" height="76" alt="Kiseki" />

# Kiseki

<p>
  <strong>在本地 mpv 观看 Emby / Jellyfin，自动同步 Bangumi 与 Trakt 观看记录。</strong><br />
  保留你原有的 mpv 环境，自带整季同版本队列、跨集字幕记忆，且无需任何服务端插件。
</p>

[![Release](https://img.shields.io/github/v/release/PiliPili-Squad/Kiseki?style=flat-square&label=release&color=4c9f85)](https://github.com/PiliPili-Squad/Kiseki/releases)
[![Userscript](https://img.shields.io/badge/userscript-Greasy%20Fork-3b434f?style=flat-square&logo=greasyfork&logoColor=white)](https://greasyfork.org/zh-CN/scripts/613472-kiseki)
[![Platform](https://img.shields.io/badge/platform-Windows%20%C2%B7%20macOS%20%C2%B7%20Linux-5c6370?style=flat-square)](https://github.com/PiliPili-Squad/Kiseki/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/PiliPili-Squad/Kiseki/ci-rust.yml?style=flat-square&label=build)](https://github.com/PiliPili-Squad/Kiseki/actions/workflows/ci-rust.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0-5c6370?style=flat-square)](LICENSE)

[English](README.md) · 简体中文

<br />

<p>
  <img src="assets/branding/workflow-dark-zh.svg#gh-dark-mode-only" alt="Kiseki 本地工作流：Emby / Jellyfin 网页端经由 Kiseki 唤起本地 mpv，并回写 Emby 与同步 Bangumi / Trakt" width="840" />
  <img src="assets/branding/workflow-light-zh.svg#gh-light-mode-only" alt="Kiseki 本地工作流：Emby / Jellyfin 网页端经由 Kiseki 唤起本地 mpv，并回写 Emby 与同步 Bangumi / Trakt" width="840" />
</p>

</div>

## 核心特性

- 自动解析 Bangumi 多季拆分条目与同日多更，并支持 Emby 历史已看回补。
- 支持 Trakt 剧集、电影与续播点同步，并与 Bangumi 统一呈现播后桌面汇总及概览页直达链接。
- 点播当前集立刻拉起 mpv，后台按选定版本与偏好回退补全整季队列。
- 加载全量 Emby 外挂字幕并保留原始标题，切集延续手动切换的字幕轨，并导入 Emby 章节标记。
- 按剧集身份追踪进度，调整播放列表不错标，重启 Kiseki 后自动重连运行中的 mpv。

<details>
<summary>实现机制：Bangumi 匹配链路与整季锁定同一发行组</summary>

- **Bangumi 匹配**：优先命中手动 `subject_map` → 通过 Emby/TMDB 流派过滤非动画（内置只读 TMDB 兜底 Key）→ 融合 Emby/TMDB 双源首播日与日 / 简 / 繁 / 港别名三级检索（`±2 天` → `±15 天` → 纯文本）→ 沿「前传 / 续集」及跨世界观关系图谱遍历并做 30 天因果剪枝 → 校验候选条目含 `±2 天` 内播出集并按容差匹配、同日多集消歧与 `±1` 周漂移保护 → 分批 `PATCH` 提交（覆盖 `429`/`5xx` 瞬态重试，v0 搜索返回 `503` 时自动切换旧版接口兜底）。
- **整季锁定同一发行组**：自动探测新版服务端 `AlternateMediaSources`，依次通过参数化剧集命名模板、Raw 原档衍生、版本指纹与内置偏好标签逐级回退；为各集分配独立 `PlaySessionId` 防 403，并预解析 302 重定向。

遇到番剧未匹配或拆季标错，欢迎到 [Sync Mismatch](https://github.com/PiliPili-Squad/Kiseki/discussions/categories/sync-mismatch) 提交反馈。

</details>

## 适合谁

- 如果你也在 Emby 追剧，习惯沿用自己调顺手的 `mpv` 配置、着色器与脚本；
- 如果你也习惯挑好偏好的版本与字幕，希望整季无缝延续、不想每切一集都重新折腾；
- 如果你也在用 Bangumi 或 Trakt 记录打卡，想要真正省心的自动同步，不必在追完后反复核对与补改；
- 如果你也主要在电脑前观看，不想为了同步再去常驻一套独立服务。

偶尔在手机或电视看过的集数，回到电脑时也会自动回补；如果长期以手机或电视为主，独立部署的同步服务会更适合你。

## 快速开始

前置准备：本地播放器（推荐 `mpv`，macOS 可用 `IINA`）与 Tampermonkey / Violentmonkey。

1. 前往 [发布页](https://github.com/PiliPili-Squad/Kiseki/releases) 下载对应平台版本的 Kiseki。
2. 前往 [Greasy Fork](https://greasyfork.org/zh-CN/scripts/613472-kiseki) 安装 Kiseki 油猴脚本，或直接安装 [`kiseki.user.js`](https://raw.githubusercontent.com/PiliPili-Squad/Kiseki/main/assets/userscripts/kiseki.user.js)。
   > 从 etlp 升级？请先卸载旧的 **etlp** 油猴脚本——改名后的 Kiseki 脚本会被视为独立脚本，两者并存可能重复发出播放请求。
3. 打开 Kiseki 选好播放器（按需连接 Bangumi / Trakt），之后在 Emby / Jellyfin 网页端正常点播即可。

关闭窗口后留在系统托盘运行（仅监听本地 `127.0.0.1:58000`，日志默认自动脱敏）。

<details>
<summary>首次启动被 macOS 或 Windows 拦截？</summary>

发布包目前未进行代码签名：

- **macOS**（提示「已损坏，无法打开」）：运行一次命令移除隔离属性即可：
  ```bash
  sudo xattr -dr com.apple.quarantine /Applications/Kiseki.app
  ```
- **Windows**：SmartScreen 选择「更多信息 → 仍要运行」；便携版请解压至 `C:\Program Files\` 以外的可写目录，以便本地 `config/` 与 `data/` 目录可写。

</details>

## 兼容说明

| 组合 | 支持程度 | 说明 |
| --- | --- | --- |
| Emby + mpv / IINA | 完整支持 | 实时进度、异步整季队列、全量外挂字幕与章节 |
| Jellyfin + mpv / IINA | 实验性支持 | 基础播放与进度回写可用，部分服务端特性有差异 |
| PotPlayer · VLC · MPC-HC · DandanPlay | 基础支持 | 拉起播放与退出时回写进度 |

`mpv`：Windows / macOS / Linux · `IINA`：macOS。

<details>
<summary>无界面 CLI、配置路径与源码构建</summary>

```bash
./kiseki                                                 # 启动本地服务（默认 127.0.0.1:58000）
./kiseki trakt-auth                                      # Trakt Device Code 授权（需先配置 TRAKT_CLIENT_ID 或 [trakt].client_id）
./kiseki bgm-mark-played --subject-id <id> --ep <ep>     # 手动标记 Bangumi 指定剧集已看
```

- ⚠️ 不要通过反向代理/隧道（nginx、Cloudflare Tunnel、frp、`ssh -L`/`-R`）暴露本地端口：转发进来的客户端都来自 loopback，会被无条件信任，`dev.http_server_token` 对 loopback 对端根本不校验。CLI `--host` 的非 loopback 监听是明文 HTTP + token 鉴权，仅限可信局域网/VPN，切勿直接暴露到公网。详见 [PRIVACY.md](PRIVACY.md#network-exposure)。
- 配置与数据目录：macOS / Linux 为 `~/.config/kiseki` 与 `~/.local/share/kiseki`，Windows 为 `%APPDATA%\kiseki` 与 `%LOCALAPPDATA%\kiseki`（便携版位于程序同级的 `config/` 与 `data/`）；日志位于 `<data-dir>/log/kiseki.log`。
- 源码构建：根目录 `cargo build --release` 构建 CLI（需 Rust `1.89+`）；桌面端在 `etlp-gui/` 目录下构建（需 Node.js 与 Tauri v2 环境）。

</details>

## 致谢

- [PiliPili-Team/etlp](https://github.com/PiliPili-Team/etlp) — Kiseki 的前身与上游项目。
- [@kjtsune/embyToLocalPlayer](https://github.com/kjtsune/embyToLocalPlayer) — 本项目的灵感来源与浏览器通信协议基础。

## 开源协议

[GNU General Public License v3.0](LICENSE)（`GPL-3.0-or-later`）。
