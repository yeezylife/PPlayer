# Kiseki 油猴脚本

[Kiseki](https://github.com/PiliPili-Squad/Kiseki) 配套浏览器脚本：在 Emby（Jellyfin 为实验性支持）网页端拦截点播，交给本地 `mpv` / `IINA` 播放，并自动同步 Bangumi 与 Trakt 观看记录。

> 需配合本地桌面端 [Kiseki](https://github.com/PiliPili-Squad/Kiseki/releases) 运行（仅监听 `127.0.0.1:58000`，完整保留原有的 `mpv.conf`、着色器与脚本）。

## 核心特性

- 自动解析 Bangumi 多季拆分条目与同日多更，并支持 Emby 历史已看回补。
- 支持 Trakt 剧集、电影与续播点同步，并与 Bangumi 统一呈现播后桌面汇总及概览页直达链接。
- 点播当前集立刻拉起 `mpv`，后台按选定版本与偏好回退补全整季队列。
- 加载全量 Emby 外挂字幕并保留原始标题，切集延续手动切换的字幕轨，并导入 Emby 章节标记。
- 从旧版 `etlp` 升级时自动迁移原有脚本设置，可在油猴菜单中调整本地服务端口。

## 快速开始

1. 前往 [GitHub Releases](https://github.com/PiliPili-Squad/Kiseki/releases) 下载对应平台版本的 Kiseki（Windows / macOS / Linux）。
2. 使用 Tampermonkey 或 Violentmonkey 安装本脚本。
3. 打开 Kiseki 选好播放器（按需连接 Bangumi / Trakt），之后在 Emby / Jellyfin 网页端正常点播即可。

## 首次启动说明

发布包目前未进行代码签名：

- **macOS**（提示「已损坏，无法打开」）：运行一次 `sudo xattr -dr com.apple.quarantine /Applications/Kiseki.app` 即可。
- **Windows**：SmartScreen 选择「更多信息 → 仍要运行」；便携版请解压至 `C:\Program Files\` 以外的可写目录。

## 项目地址与反馈

- GitHub 仓库：[PiliPili-Squad/Kiseki](https://github.com/PiliPili-Squad/Kiseki)
- Bangumi / Trakt 未匹配或标错季反馈：[Discussions · Sync Mismatch](https://github.com/PiliPili-Squad/Kiseki/discussions/categories/sync-mismatch)
- 程序故障反馈：[Issues](https://github.com/PiliPili-Squad/Kiseki/issues)
