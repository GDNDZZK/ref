# Third-party notices / 第三方声明

## All archives / 全部归档

The `tui`, `web`, `gui` and `all` archives share this guide. It covers the two GUI libraries below, not every dependency. See [third-party license texts](third-party-licenses.md) for their notices and the [root LICENSE](../LICENSE) for the GNU GPLv3 text. The `tui` and `web` archives do not include the GUI.

`tui`、`web`、`gui` 和 `all` 共用本导读。本文介绍下列两个 GUI 库，并非全部依赖清单。两库的声明见[第三方许可原文](third-party-licenses.md)，GNU GPLv3 正文见[根目录 LICENSE](../LICENSE)。`tui` 和 `web` 归档不含 GUI。

**Finding the matching source.** On the [ref releases page][releases], select the tag matching the version in your archive name. Open the ref source tree at that tag, not the default branch. For each upstream download below, compare the SHA-256 of the compressed file with the listed value before unpacking. These component sources do not by themselves constitute the complete Corresponding Source for ref.

**查找同版源码。** 在 [ref 发布页][releases] 选择与归档文件名中版本号一致的标签，打开该标签的 ref 源码树，不要使用默认分支。下载下列上游源码包后，先将压缩文件的 SHA-256 与所列值比对，再解压。这两项组件源码本身不构成 ref 的完整对应源码。

## GUI in `gui` and `all` / `gui` 与 `all` 中的图形界面

### md4c 0.5.2

**The GUI statically links a modified copy of md4c for Markdown parsing.** Upstream license: [MIT](third-party-licenses.md#md4c).

**GUI 静态链接经修改的 md4c，用于解析 Markdown。** 上游许可：[MIT](third-party-licenses.md#md4c)。

- [Upstream source archive / 上游源码包][md4c] · `release-0.5.2` · `729e6b8b320caa96328968ab27d7db2235e4fb47`
- SHA-256: `55d0111d48fb11883aaee91465e642b8b640775a4d6993c2d0e7a8092758ef21`

For the **modified source**, take `md4c.c`, `md4c.h`, `entity.c`, `entity.h` and the accompanying `CMakeLists.txt` from `gui/third_party/md4c/` at the matching ref tag. Compare the four C and header files with upstream `src/`. Only `md4c.c` and `md4c.h` differ.

获取**修改后的源码**时，从 ref 对应标签的 `gui/third_party/md4c/` 取出 `md4c.c`、`md4c.h`、`entity.c`、`entity.h` 和配套的 `CMakeLists.txt`。将这四个 `.c` 和 `.h` 文件与上游 `src/` 对比，只有 `md4c.c` 和 `md4c.h` 不同。

| Date / 日期 | Changes by ref | ref 的修改 |
| --- | --- | --- |
| 2026-12-23 | Require `~~` for strikethrough; keep a single `~` literal. | 仅以 `~~` 标记删除线，单个 `~` 保留为原文。 |
| 2026-12-28 | Report reference definition lines without list or quote prefixes. Collect, share and bind references for links and images. Adjust error handling and memory cleanup. | 报告去掉列表或引用块前缀的引用定义行；为链接和图片收集、共享和绑定引用；调整错误处理和内存清理。 |
| 2026-12-29 | Recognize `[~]` and `[-]` as task markers in list items when followed by whitespace and nonempty text on the same line. Preserve whole tabs after removing structural indentation from code blocks. | 列表项中，`[~]` 和 `[-]` 后有空白分隔且同一行有非空正文时，将其识别为任务标记。去除代码块的结构缩进后，保留完整的制表符。 |

The extended parser ABI is local to ref. Zero-initialize `MD_PARSER` and rebuild all callers with the matching header.

扩展后的解析器 ABI 仅供 ref 使用。请将 `MD_PARSER` 初始化为全零，并用配套头文件一同重新编译所有调用方。

### QCoro 0.13.0

**The GUI uses QCoro for C++ coroutines with Qt.** Its client links `QCoro6::Core` and `QCoro6::WebSockets`. Upstream license: [MIT and source attributions](third-party-licenses.md#qcoro).

**GUI 使用 QCoro 在 Qt 中支持 C++ 协程。** 客户端链接 `QCoro6::Core` 和 `QCoro6::WebSockets`。上游许可与署名见 [MIT 原文及源码声明](third-party-licenses.md#qcoro)。

- [Upstream source archive / 上游源码包][qcoro] · `v0.13.0` · `98f23d8d8d67e9e24217d268927faec97c713fb0`
- SHA-256: `4bff7513c5c8e301b66308df05795043b1792ed16381a484e5c990171b8ff19e`

Use the archive above for QCoro source. `gui/scripts/versions.sh` pins the download under `danvratil/qcoro`, which redirects to `qcoro/qcoro`. `gui/scripts/build-deps.sh` verifies the archive and applies no source patches. It selects Qt 6 with Network and WebSockets support.

QCoro 源码取自上述归档。`gui/scripts/versions.sh` 固定的 `danvratil/qcoro` 下载地址重定向至 `qcoro/qcoro`。`gui/scripts/build-deps.sh` 校验归档，不对源码打补丁；脚本选用 Qt 6，并启用 Network 和 WebSockets 支持。

## Windows Setup / Windows 安装器

Portable ZIPs do not include Setup. If a release offers Setup, the GUI notices above apply to its embedded `all` ZIP, not to the installer engine. For installer notices see the [Windows installation instructions](../README.md).

便携 ZIP 不含安装器。若发布版本提供安装器，上述 GUI 声明适用于其内嵌的 `all` ZIP，不适用于安装引擎。安装器声明见 [Windows 安装说明](../README.zh-CN.md)。

## Optional external Git / 选装外部 Git

PortableGit is not bundled with ref. The source for Setup's optional download is the official [Git for Windows `v2.56.1.windows.2` release][git]. See the [upstream license overview][git-licenses] and the notices in PortableGit. Use `etc/package-versions.txt` in that distribution to identify each package and version when looking for its source. The Git tag alone does not identify all package sources.

ref 不捆绑 PortableGit。安装器选装项的下载来源为 [Git for Windows `v2.56.1.windows.2` 官方发布页][git]。请查阅[上游许可概览][git-licenses]和 PortableGit 内的声明。查找源码时，请按该发行包的 `etc/package-versions.txt` 逐项确认包名和版本；仅凭 Git 标签无法确定所有分包的源码。

[releases]: https://github.com/GDNDZZK/ref/releases
[md4c]: https://github.com/mity/md4c/archive/refs/tags/release-0.5.2.tar.gz
[qcoro]: https://github.com/danvratil/qcoro/archive/refs/tags/v0.13.0.tar.gz
[git]: https://github.com/git-for-windows/git/releases/tag/v2.56.1.windows.2
[git-licenses]: https://gitforwindows.org/faq#licenses
