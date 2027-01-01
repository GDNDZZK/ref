# Third-party notices / 第三方声明

## All archives / 全部归档

`scripts/package.sh` includes `ref-server` and this guide in `tui`, `web`, `gui` and `all`. `all` combines the three frontends. See the [license texts and direct dependencies](third-party-licenses.md) and [GNU GPLv3](../LICENSE). **Unverified:** final binaries, transitive notices, distribution rights and complete Corresponding Source. This is a build-based index, not clearance to distribute.

`scripts/package.sh` 将 `ref-server` 和本文放入 `tui`、`web`、`gui`、`all`；`all` 合并三个前端。见[许可原文与直接依赖](third-party-licenses.md)及 [GNU GPLv3](../LICENSE)。本文依据构建配置，不代表已获分发许可。最终二进制、传递依赖声明、分发授权及完整对应源码均**未验证**。

**Source / 源码** · Select the archive's tag on the [ref releases page][releases], not the default branch. Use that tree's build scripts and lockfiles; check download hashes where listed. / 在 [ref 发布页][releases] 按归档版本选择同名标签，不用默认分支。取该版构建脚本与锁文件，按所列摘要校验下载。

- [Rust](third-party-licenses.md#rust) · `Cargo.lock` covers the workspace, including the Windows GUI's static `ref-win-install` guard and Setup's `ref-maint`. The separate launcher is `scripts/windows/ref-launcher.rs`. / 工作区包括 Windows GUI 静态启动守卫和安装维护器；启动器单独编译。
- `rusqlite` enables `bundled` / 启用内置 [SQLite 3.54.1](https://static.crates.io/crates/libsqlite3-sys/libsqlite3-sys-0.39.1.crate) (`sqlite3/sqlite3.c`, [public domain / 公有领域](https://sqlite.org/copyright.html)); `libsqlite3-sys` 0.39.1 bindings / 绑定：© 2014 The rusqlite developers, MIT.

## Web and GUI rendering / Web 与 GUI 渲染

See [JavaScript packages, copyright and sources](third-party-licenses.md#javascript). / 详见 [JS 包、版权与源码](third-party-licenses.md#javascript)。

- **Mermaid diagrams / 图表** · [pele 1.13.0](https://github.com/obsidianmd/pele/tree/1.13.0), not a direct `mermaid` dependency. Web imports `pele`; GUI transpiles `pele.global.js` for QJSEngine. / Web 导入 `pele`，GUI 转译后内嵌，并非直接依赖 `mermaid` 包。含 [Lucide 1.14.0](https://github.com/lucide-icons/lucide/tree/1.14.0) `rotate-ccw` 的[署名与条款 / MIT and ISC notices](third-party-licenses.md#pele)。
- **Math / 公式** · Both use `mathjax-full` 3.2.2 despite its `devDependencies` entry. GUI bundles and downlevels it via `web/scripts/build-gui-math.mjs`. / 两端均用 MathJax SVG，虽列作开发依赖，GUI 仍转译并内嵌。[TeX SVG glyph data / 字形数据](https://github.com/mathjax/MathJax-src/tree/ad8f5c21cb810236551da8c6512ba733e67357ee/ts/output/svg/fonts/tex) © 2018–2022 The MathJax Consortium, [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
- **Fonts / 字体** · GUI queries system fonts. KaTeX 0.19.1 is locked but no import was found in `web/src`; inclusion of KaTeX or its fonts is **unverified**. / GUI 查询系统字体。锁文件含 KaTeX，`web/src` 未见导入；是否随包分发其代码或字体**未验证**。[KaTeX TTF](https://registry.npmjs.org/katex/-/katex-0.19.1.tgz) (`dist/fonts`): © 2009–2010 Design Science, Inc.; © 2014–2018 Khan Academy, [SIL Open Font License 1.1](https://openfontlicense.org/open-font-license-official-text/), reserved names per font / 保留名称见各字体。

## GUI in `gui` and `all` / `gui` 与 `all` 中的图形界面

### Qt 6.12.0

**The GUI uses shared Qt libraries under GNU LGPLv3 where offered.** You may modify and replace these libraries and reverse engineer the combined work to debug those modifications. See [LGPLv3](third-party-licenses.md#lgplv3) and [GPLv3](../LICENSE).

**GUI 动态使用 Qt，提供 GNU LGPLv3 选项的库按该许可使用。** 你可以修改、替换这些库，并为调试修改而逆向工程组合作品。见 [LGPLv3](third-party-licenses.md#lgplv3) 和 [GPLv3](../LICENSE)。

[6.12.0 sources / 源码](https://download.qt.io/archive/qt/6.12/6.12.0/submodules/) · [Module terms / 模块许可](https://doc.qt.io/qt-6/licensing.html) · [Qt Core](https://github.com/qt/qtbase/blob/v6.12.0/src/corelib/global/qglobal.cpp) © 2021 The Qt Company Ltd., © 2017 Intel Corporation; [WebSockets](https://github.com/qt/qtwebsockets/blob/v6.12.0/src/websockets/qwebsocket.h) © 2016 Kurt Pattyn; other credits per source file / 其他署名见各源文件。

`gui/scripts/versions.sh` pins Qt. The GUI uses Core, Gui, Network, WebSockets, QML, Quick, Quick Controls, SVG and Linux DBus. `gui/cmake/Deploy.cmake` scans for QML modules and plugins. Exact deployed components, their license branches and embedded third-party code are **unverified**. / 版本见上述脚本。部署时扫描 QML 与插件，实际模块、各自许可分支及内嵌第三方代码**未验证**。

**Replacement / 替换** · Quit the GUI. In a copy of the portable archive, replace the library with a modified ABI-compatible build for the same target. Keep filenames and matching plugins/QML. Restart `ref-gui` (`ref.app` on macOS). Signing, updates and any required re-signing or relinking steps are **unverified**.

退出 GUI，在便携包副本中用同一平台、ABI 兼容的修改版替换原库，保留文件名并配套更新插件和 QML，再启动 GUI。签名、更新对替换的影响及所需重签或重链步骤**未验证**。

| Platform / 平台 | Library location / 库位置 |
| --- | --- |
| Windows | DLLs beside / 同目录 `ref-gui.exe` |
| Linux | `lib/` (`FixLinuxRpath.cmake` adjusts RUNPATH / 调整运行路径) |
| macOS | `ref.app/Contents/Frameworks/` |

### Other GUI components / 其他 GUI 组件

- [KSyntaxHighlighting 6.31.0](https://download.kde.org/stable/frameworks/6.31/syntax-highlighting-6.31.0.tar.xz) · `src/lib`, `src/quick` C++: [MIT](https://github.com/KDE/syntax-highlighting/blob/v6.31.0/LICENSES/MIT.txt), © Volker Krause, Jonathan Poelen, Christoph Cullmann, Eike Hein, Dominik Haumann, Kai Uwe Broulik, Sebastian Pipping. `QRC_SYNTAX` defaults on. Definitions and themes have separate terms (including GPL and LGPL); individual credits and license versions **unverified**. / 默认内嵌语法定义；语法和主题另有条款（含 GPL、LGPL），逐件署名和许可版本**未验证**。见 `data/syntax`, `data/themes`, `LICENSES/`。
- Linux [fcitx5-qt 5.1.16](https://github.com/fcitx/fcitx5-qt/tree/5.1.16) · `libfcitx5platforminputcontextplugin.so`, © CSSlayer, The Qt Company Ltd. and other contributors. [BSD-3-Clause](https://github.com/fcitx/fcitx5-qt/blob/5.1.16/LICENSES/BSD-3-Clause.txt) in `main.cpp`; Qt 6 also builds [font.cpp](https://github.com/fcitx/fcitx5-qt/blob/5.1.16/qt5/platforminputcontext/font.cpp) ([GPL-2.0-or-later](https://www.gnu.org/licenses/old-licenses/gpl-2.0.html)). / Qt 6 插件也编入 GPL 文件，不能统称 BSD。
- Windows **Microsoft Visual C++ Runtime** · © Microsoft Corporation. `InstallRequiredSystemLibraries` copies CRT DLLs despite `--no-compiler-runtime`. Proprietary [Visual Studio Community terms](https://visualstudio.microsoft.com/license-terms/) and [redistribution rules](https://learn.microsoft.com/en-us/cpp/windows/redistributing-visual-cpp-files) apply; ref redistributes the DLLs under the Community terms for open-source projects. ref's [additional permission](../LICENSE.EXCEPTION) under GPLv3 section 7 allows combining with them. DLL versions and the per-file REDIST list **unverified**. / CMake 另行部署 CRT，按 Visual Studio Community 版面向开源项目的条款分发。ref 依 GPLv3 第 7 条给予[附加许可](../LICENSE.EXCEPTION)，允许与其组合。DLL 版本及逐文件 REDIST 清单**未验证**。
- `gui/` adapts early LightBlueCube/qutie code. Original revision, copyright and terms **unverified**. / 部分 GUI 改编自早期 LightBlueCube/qutie，原修订、版权及许可**未验证**。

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

Portable ZIPs omit Setup. Its embedded `all` ZIP is covered above. Both Windows targets use `SetupArchitecture=x86`, `ArchiveExtraction=basic` and the [default loader](https://jrsoftware.org/inno-setup/documentation/topic_setup_usesetupldr.htm). / 便携 ZIP 不含安装器。安装器内嵌的 `all` ZIP 适用上述声明；两个目标都使用 x86 引擎、basic 解包和默认加载器。

- [Inno Setup and SetupLdr 7.1.1](https://github.com/jrsoftware/issrc/tree/is-7_1_1) · [Inno Setup License](https://github.com/jrsoftware/issrc/blob/is-7_1_1/license.txt) · <https://jrsoftware.org/>. Copyright (C) 1997-2026 Jordan Russell. All rights reserved. Portions Copyright (C) 2000-2026 Martijn Laan. All rights reserved.
- [English](https://github.com/jrsoftware/issrc/blob/is-7_1_1/Files/Default.isl) and [简体中文](https://github.com/jrsoftware/issrc/blob/is-7_1_1/Files/Languages/ChineseSimplified.isl) messages (Chinese maintainer / 中文维护者：Zhenghan Yang). Separate translation terms **unverified** / 翻译的单独条款**未验证**。
- **Made using RemObjects Pascal Script** · <https://www.remobjects.com/ps> · Copyright (C) 2000-2014 by Carlo Kok and RemObjects Software, LLC. [RemObjects Pascal Script license](https://github.com/jrsoftware/issrc/blob/is-7_1_1/Components/UniPs/LICENSE.md) · [Inno source / 内含源码](https://github.com/jrsoftware/issrc/tree/is-7_1_1/Components/UniPs) (`rev.txt`: `246a51fd8ec18e011178dbcf14022709289a9b0d`).
- **basic** · Igor Pavlov, 7-Zip [LZMA SDK 26.02](https://github.com/ip7z/7zip/releases/download/26.02/lzma2602.7z), 7z ANSI-C decoder: [public domain / 公有领域](https://7-zip.org/sdk.html). This does not cover enhanced DLLs or SetupLdr. / 此声明不涵盖增强解码 DLL 或加载器。

**SetupLdr decoder — Unverified / 加载器解码器未验证** · LzmaDecode © 1999–2006 Igor Pavlov. The [SBOM](https://github.com/jrsoftware/issrc/blob/is-7_1_1/SBOM.spdx.json) and [header](https://github.com/jrsoftware/issrc/blob/is-7_1_1/Projects/Src/Compression.LZMA1SmallDecompressor/LzmaDecode/LzmaDecode.h) say **4.40**, but the [link unit](https://github.com/jrsoftware/issrc/blob/is-7_1_1/Projects/Src/Compression.LZMA1SmallDecompressor.pas) says **4.43**. The header offers GNU LGPL or Common Public License (CPL), with an interface-linking exception, not an exemption for changes to the file. The actual `LzmaDecodeInno-x86.obj` revision, [wrapper and helper changes](https://github.com/jrsoftware/issrc/blob/is-7_1_1/Projects/Src/Compression.LZMA1SmallDecompressor/LzmaDecode/LzmaDecodeInno.c), license choice and source/relinking obligations are **unverified**.

SBOM 与头文件标 4.40，链接单元注释标 4.43。旧头允许 LGPL 或 CPL 二选一；接口链接例外不豁免对该文件的修改。实际 OBJ 对应源码、包装代码及辅助函数的改动、许可选择与版本、例外范围、通知及源码和重链义务均**未验证**。

## Optional external Git / 选装外部 Git

PortableGit is **not bundled**. If selected, Setup downloads it on the user's machine directly from the official [Git for Windows `v2.56.1.windows.2` release][git]. Setup checks the pinned digest and Authenticode signature before extraction. See the [license overview][git-licenses] and bundled notices. Use PortableGit's `etc/package-versions.txt` to locate individual sources; the Git tag alone is insufficient. Per-package sources and notice retention are **unverified**.

ref **不捆绑 PortableGit**。选装时，安装器在用户端从 [Git for Windows `v2.56.1.windows.2` 官方发布页][git] 直取，解包前核验固定摘要及 Authenticode 签名。见[许可概览][git-licenses]和 PortableGit 内的声明。请按 `etc/package-versions.txt` 查找各分包源码，不能只看 Git 标签。各分包源码及声明保留情况**未验证**。

[releases]: https://github.com/GDNDZZK/ref/releases
[md4c]: https://github.com/mity/md4c/archive/refs/tags/release-0.5.2.tar.gz
[qcoro]: https://github.com/danvratil/qcoro/archive/refs/tags/v0.13.0.tar.gz
[git]: https://github.com/git-for-windows/git/releases/tag/v2.56.1.windows.2
[git-licenses]: https://gitforwindows.org/faq#licenses
