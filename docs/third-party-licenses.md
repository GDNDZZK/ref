# Third-party licenses / 第三方许可原文

For package scope, source downloads and modifications, see [Third-party notices](third-party-notices.md).

适用包型、源码下载和修改说明见[第三方声明](third-party-notices.md)。

## md4c

md4c 0.5.2 — [`LICENSE.md`](https://github.com/mity/md4c/blob/release-0.5.2/LICENSE.md) · `gui/third_party/md4c/LICENSE.md`

```text

# The MIT License (MIT)

Copyright © 2016-2024 Martin Mitáš

Permission is hereby granted, free of charge, to any person obtaining a
copy of this software and associated documentation files (the “Software”),
to deal in the Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, sublicense,
and/or sell copies of the Software, and to permit persons to whom the
Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included
in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED “AS IS”, WITHOUT WARRANTY OF ANY KIND, EXPRESS
OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
IN THE SOFTWARE.
```

Copyright line in `md4c.c`, `md4c.h`, `entity.c` and `entity.h` / 四个源码文件中的版权行：

```text
Copyright (c) 2016-2024 Martin Mitáš
```

## QCoro

QCoro 0.13.0 — [`LICENSE`](https://github.com/qcoro/qcoro/blob/v0.13.0/LICENSE)

```text
MIT License

Copyright (c) 2022 Daniel Vrátil <dvratil@kde.org>

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

File notices from the [QCoro Coro, Core, Network and WebSockets sources](https://github.com/qcoro/qcoro/tree/v0.13.0/qcoro) (duplicates omitted) / QCoro 的 Coro、Core、Network 和 WebSockets 源码中的文件声明（已去重）：

```text
// SPDX-FileCopyrightText: 2021 Daniel Vrátil <dvratil@kde.org>
// SPDX-FileCopyrightText: 2021-2023 Daniel Vrátil <dvratil@kde.org>
// SPDX-FileCopyrightText: 2022 Daniel Vrátil <dvratil@kde.org>
// SPDX-FileCopyrightText: 2023 Daniel Vrátil <dvratil@kde.org>
// SPDX-FileCopyrightText: 2024 Daniel Vrátil <dvratil@kde.org>
// SPDX-FileCopyrightText: 2025 Daniel Vrátil <dvratil@kde.org>
// SPDX-License-Identifier: MIT
```

Source credits / 源码署名与出处：

[`qcoro/qcoroasyncgenerator.h`](https://github.com/qcoro/qcoro/blob/v0.13.0/qcoro/qcoroasyncgenerator.h#L5-L6)

```text
// Based on cppcoro::async_generator (c) Lewis Baker, published under MIT license
// https://github.com/lewissbaker/cppcoro/blob/master/include/cppcoro/async_generator.hpp
```

[`qcoro/core/qcorosignal.h`](https://github.com/qcoro/qcoro/blob/v0.13.0/qcoro/core/qcorosignal.h#L141)

```text
// Based on https://stackoverflow.com/a/77026174/4601437
```

## Direct dependencies / 直接依赖

Package links download the exact crates.io or npm archive, including its license files where provided. Check `checksum` in `Cargo.lock` or `resolution.integrity` in `web/pnpm-lock.yaml`. Credits are abbreviated; license expressions are upstream declarations, not choices. This includes build, test and platform dependencies, not the transitive graph or a per-binary inventory.

包名链接为指定版本的官方包，含上游所附许可文件。按锁文件校验摘要。版权为简表，许可表达式按上游声明，不代表已选定分支。含构建、测试和平台依赖，不含完整传递依赖，不代表每个包都进入二进制。`?` = copyright unverified / 版权未验证。

License texts / 许可原文：[MIT](https://opensource.org/license/mit) · [Apache-2.0](#apache-20) · [BSD-3-Clause](#bsd-3-clause) · [ISC](https://opensource.org/license/isc) · [BSL-1.0](https://www.boost.org/LICENSE_1_0.txt) · [CC0-1.0](https://creativecommons.org/publicdomain/zero/1.0/legalcode) · [MIT-0](https://opensource.org/license/mit-0) · [Unlicense](https://unlicense.org/) · [Zlib](https://zlib.net/zlib_license.html).

### Rust

External direct dependencies of workspace packages in `Cargo.lock` / 工作区各包直接引用的外部 crate。`ts-rs` 的 [MIT 原文 / license](https://github.com/Aleph-Alpha/ts-rs/blob/7182ad8289596097235406b715fa04506443b4ad/LICENSE) 见对应源码提交。

- [Rust standard library / 标准库](https://github.com/rust-lang/rust/tree/stable/library) · © The Rust Project Contributors, [Apache-2.0 OR MIT, with exceptions / 例外见原文](https://github.com/rust-lang/rust/blob/stable/COPYRIGHT). `stable` moves; exact release build unverified / 实际构建版本未验证。
- `image` · This software is based in part on the work of the Independent JPEG Group. © 1991–2014 Thomas G. Lane, Guido Vollbeding. See `src/codecs/jpeg/transform.rs` for IJG terms / IJG 条款见包内该文件。

| Package / 源包 | License / 许可 | © |
| --- | --- | --- |
| [anyhow 1.0.104](https://static.crates.io/crates/anyhow/anyhow-1.0.104.crate) | MIT OR Apache-2.0 | ? |
| [arboard 3.7.0](https://static.crates.io/crates/arboard/arboard-3.7.0.crate) | MIT OR Apache-2.0 | 2022 The Arboard contributors |
| [axum 0.8.9](https://static.crates.io/crates/axum/axum-0.8.9.crate) | MIT | 2019 axum Contributors |
| [base64 0.22.1](https://static.crates.io/crates/base64/base64-0.22.1.crate) | MIT OR Apache-2.0 | 2015 Alice Maz |
| [brotli 9.1.1](https://static.crates.io/crates/brotli/brotli-9.1.1.crate) | BSD-3-Clause AND MIT | 2016 Dropbox, Inc.; 2009, 2010, 2013-2016 by the Brotli Authors. |
| [chacha20poly1305 0.10.1](https://static.crates.io/crates/chacha20poly1305/chacha20poly1305-0.10.1.crate) | Apache-2.0 OR MIT | 2019 The RustCrypto Project Developers |
| [chardetng 1.0.0](https://static.crates.io/crates/chardetng/chardetng-1.0.0.crate) | Apache-2.0 OR MIT | Mozilla Foundation |
| [chrono 0.4.45](https://static.crates.io/crates/chrono/chrono-0.4.45.crate) | MIT OR Apache-2.0 | 2014, Kang Seonghoon. |
| [clap 4.6.7](https://static.crates.io/crates/clap/clap-4.6.7.crate) | MIT OR Apache-2.0 | Individual contributors |
| [crc32fast 1.5.3](https://static.crates.io/crates/crc32fast/crc32fast-1.5.3.crate) | MIT OR Apache-2.0 | 2018 Sam Rijs, Alex Crichton and contributors |
| [crossterm 0.29.0](https://static.crates.io/crates/crossterm/crossterm-0.29.0.crate) | MIT | 2019 Timon |
| [dirs 6.0.0](https://static.crates.io/crates/dirs/dirs-6.0.0.crate) | MIT OR Apache-2.0 | 2018-2019 dirs-rs contributors |
| [dom_query 0.29.0](https://static.crates.io/crates/dom_query/dom_query-0.29.0.crate) | MIT | 2023 Mykola Humanov |
| [dom_smoothie 0.19.0](https://static.crates.io/crates/dom_smoothie/dom_smoothie-0.19.0.crate) | MIT | 2024 Mykola Humanov |
| [dunce 1.0.5](https://static.crates.io/crates/dunce/dunce-1.0.5.crate) | CC0-1.0 OR MIT-0 OR Apache-2.0 | ? |
| [encoding_rs 0.8.42](https://static.crates.io/crates/encoding_rs/encoding_rs-0.8.42.crate) | (Apache-2.0 OR MIT) AND BSD-3-Clause | Mozilla Foundation; WHATWG (Apple, Google, Mozilla, Microsoft). |
| [fast_image_resize 6.1.0](https://static.crates.io/crates/fast_image_resize/fast_image_resize-6.1.0.crate) | MIT OR Apache-2.0 | 2021 Kirill Kuzminykh |
| [flate2 1.1.10](https://static.crates.io/crates/flate2/flate2-1.1.10.crate) | MIT OR Apache-2.0 | 2014-2026 Alex Crichton |
| [futures-util 0.3.34](https://static.crates.io/crates/futures-util/futures-util-0.3.34.crate) | MIT OR Apache-2.0 | 2016 Alex Crichton; 2017 The Tokio Authors |
| [gif 0.14.2](https://static.crates.io/crates/gif/gif-0.14.2.crate) | MIT OR Apache-2.0 | 2015 nwin |
| [globset 0.4.21](https://static.crates.io/crates/globset/globset-0.4.21.crate) | Unlicense OR MIT | 2015 Andrew Gallant |
| [hkdf 0.12.4](https://static.crates.io/crates/hkdf/hkdf-0.12.4.crate) | MIT OR Apache-2.0 | 2015-2018 Vlad Filippov; 2018-2021 RustCrypto Developers |
| [hmac 0.12.1](https://static.crates.io/crates/hmac/hmac-0.12.1.crate) | MIT OR Apache-2.0 | 2017 Artyom Pavlov |
| [hyper 1.12.0](https://static.crates.io/crates/hyper/hyper-1.12.0.crate) | MIT | 2014-2026 Sean McArthur |
| [hyper-util 0.1.21](https://static.crates.io/crates/hyper-util/hyper-util-0.1.21.crate) | MIT | 2023-2025 Sean McArthur |
| [ignore 0.4.34](https://static.crates.io/crates/ignore/ignore-0.4.34.crate) | Unlicense OR MIT | 2015 Andrew Gallant |
| [image 0.25.10](https://static.crates.io/crates/image/image-0.25.10.crate) | MIT OR Apache-2.0 | ?; `insert_as_doc`: 2018 Guillaume Gomez; IJG ↑ |
| [libc 0.2.191](https://static.crates.io/crates/libc/libc-0.2.191.crate) | MIT OR Apache-2.0 | The Rust Project Developers |
| [open 5.4.5](https://static.crates.io/crates/open/open-5.4.5.crate) | MIT | 2015 Sebastian Thiel |
| [percent-encoding 2.3.2](https://static.crates.io/crates/percent-encoding/percent-encoding-2.3.2.crate) | MIT OR Apache-2.0 | 2013-2025 The rust-url developers |
| [png 0.18.1](https://static.crates.io/crates/png/png-0.18.1.crate) | MIT OR Apache-2.0 | 2015 nwin |
| [pulldown-cmark 0.13.5](https://static.crates.io/crates/pulldown-cmark/pulldown-cmark-0.13.5.crate) | MIT | 2015 Google Inc. All rights reserved. |
| [quick-xml 0.42.0](https://static.crates.io/crates/quick-xml/quick-xml-0.42.0.crate) | MIT | 2016 Johann Tuffe |
| [rand 0.9.5](https://static.crates.io/crates/rand/rand-0.9.5.crate) | MIT OR Apache-2.0 | 2018 Developers of the Rand project; 2014 The Rust Project Developers |
| [ratatui 0.30.2](https://static.crates.io/crates/ratatui/ratatui-0.30.2.crate) | MIT | 2016-2022 Florian Dehau; 2023-2025 The Ratatui Developers |
| [rawzip 0.5.3](https://static.crates.io/crates/rawzip/rawzip-0.5.3.crate) | MIT | ? |
| [rcgen 0.14.10](https://static.crates.io/crates/rcgen/rcgen-0.14.10.crate) | MIT OR Apache-2.0 | 2019-2026 est31 &lt;MTest31@outlook.com&gt; and contributors |
| [regex 1.13.1](https://static.crates.io/crates/regex/regex-1.13.1.crate) | MIT OR Apache-2.0 | 2014 The Rust Project Developers |
| [reqwest 0.13.5](https://static.crates.io/crates/reqwest/reqwest-0.13.5.crate) | MIT OR Apache-2.0 | 2016-2026 Sean McArthur |
| [rusqlite 0.41.1](https://static.crates.io/crates/rusqlite/rusqlite-0.41.1.crate) | MIT | 2014 The rusqlite developers |
| [rustls 0.23.46](https://static.crates.io/crates/rustls/rustls-0.23.46.crate) | Apache-2.0 OR ISC OR MIT | 2016 Joseph Birr-Pixton |
| [rustls-pki-types 1.15.1](https://static.crates.io/crates/rustls-pki-types/rustls-pki-types-1.15.1.crate) | MIT OR Apache-2.0 | 2023 Dirkjan Ochtman &lt;dirkjan@ochtman.nl&gt; |
| [scrypt 0.11.0](https://static.crates.io/crates/scrypt/scrypt-0.11.0.crate) | MIT OR Apache-2.0 | 2021-2023 The RustCrypto Project Developers |
| [semver 1.0.28](https://static.crates.io/crates/semver/semver-1.0.28.crate) | MIT OR Apache-2.0 | ? |
| [serde 1.0.229](https://static.crates.io/crates/serde/serde-1.0.229.crate) | MIT OR Apache-2.0 | ? |
| [serde_json 1.0.154](https://static.crates.io/crates/serde_json/serde_json-1.0.154.crate) | MIT OR Apache-2.0 | ?; `src/lexical`: Alexander Huszagh |
| [sha2 0.10.9](https://static.crates.io/crates/sha2/sha2-0.10.9.crate) | MIT OR Apache-2.0 | 2006-2009 Graydon Hoare; 2009-2013 Mozilla Foundation; 2016 Artyom Pavlov |
| [similar 2.7.0](https://static.crates.io/crates/similar/similar-2.7.0.crate) | Apache-2.0 | ? |
| [subtle 2.6.1](https://static.crates.io/crates/subtle/subtle-2.6.1.crate) | [BSD-3-Clause](#bsd-3-clause) | 2016-2017 Isis Agora Lovecruft, Henry de Valence. All rights reserved.; 2016-2024 Isis Agora Lovecruft. All rights reserved. |
| [syntect 5.3.0](https://static.crates.io/crates/syntect/syntect-5.3.0.crate) | MIT | 2017 Tristan Hume, Keith Hall, Google Inc and other contributors |
| [thiserror 2.0.21](https://static.crates.io/crates/thiserror/thiserror-2.0.21.crate) | MIT OR Apache-2.0 | ? |
| [time 0.3.55](https://static.crates.io/crates/time/time-0.3.55.crate) | MIT OR Apache-2.0 | Jacob Pratt et al. |
| [tokio 1.54.1](https://static.crates.io/crates/tokio/tokio-1.54.1.crate) | MIT | Tokio Contributors |
| [tokio-rustls 0.26.6](https://static.crates.io/crates/tokio-rustls/tokio-rustls-0.26.6.crate) | MIT OR Apache-2.0 | 2017 quininer kel |
| [tokio-tungstenite 0.30.0](https://static.crates.io/crates/tokio-tungstenite/tokio-tungstenite-0.30.0.crate) | MIT | 2017 Daniel Abramov; 2017 Alexey Galakhov |
| [tokio-util 0.7.20](https://static.crates.io/crates/tokio-util/tokio-util-0.7.20.crate) | MIT | Tokio Contributors |
| [tracing 0.1.44](https://static.crates.io/crates/tracing/tracing-0.1.44.crate) | MIT | 2019 Tokio Contributors |
| [tracing-subscriber 0.3.23](https://static.crates.io/crates/tracing-subscriber/tracing-subscriber-0.3.23.crate) | MIT | 2019 Tokio Contributors |
| [ts-rs 12.0.1](https://static.crates.io/crates/ts-rs/ts-rs-12.0.1.crate) | MIT | 2020 Aleph Alpha GmbH |
| [unicode-segmentation 1.13.3](https://static.crates.io/crates/unicode-segmentation/unicode-segmentation-1.13.3.crate) | MIT OR Apache-2.0 | 2015 The Rust Project Developers |
| [unicode-width 0.2.3](https://static.crates.io/crates/unicode-width/unicode-width-0.2.3.crate) | MIT OR Apache-2.0 | 2015 The Rust Project Developers |
| [url 2.5.8](https://static.crates.io/crates/url/url-2.5.8.crate) | MIT OR Apache-2.0 | 2013-2025 The rust-url developers |
| [windows-core 0.62.2](https://static.crates.io/crates/windows-core/windows-core-0.62.2.crate) | MIT OR Apache-2.0 | Microsoft Corporation. |
| [windows-sys 0.61.2](https://static.crates.io/crates/windows-sys/windows-sys-0.61.2.crate) | MIT OR Apache-2.0 | Microsoft Corporation. |
| [xxhash-rust 0.8.19](https://static.crates.io/crates/xxhash-rust/xxhash-rust-0.8.19.crate) | BSL-1.0 | ? |
| [zune-jpeg 0.5.15](https://static.crates.io/crates/zune-jpeg/zune-jpeg-0.5.15.crate) | MIT OR Apache-2.0 OR Zlib | zune-image developers |

### JavaScript

`web/pnpm-lock.yaml` · `web/package.json` → `dependencies` + `devDependencies` (†). Source links use the npm `gitHead` or upstream version tag. `@types` packages contain the declarations themselves. / † 开发依赖。源码链接按 npm 提交号或上游版本标签；`@types` 包内即声明源文件。

| Package / 发布包 | Source / 源码 | License / 许可 | © |
| --- | --- | --- | --- |
| [@noble/ciphers 2.4.0](https://registry.npmjs.org/@noble/ciphers/-/ciphers-2.4.0.tgz) | [d9e8a6a599](https://github.com/paulmillr/noble-ciphers/tree/d9e8a6a599e7ed729d9be03854c46a3c73bd9a79) | MIT | 2022 Paul Miller (https://paulmillr.com); 2016 Thomas Pornin &lt;pornin@bolet.org&gt; |
| [@noble/hashes 2.4.0](https://registry.npmjs.org/@noble/hashes/-/hashes-2.4.0.tgz) | [663c2aeeff](https://github.com/paulmillr/noble-hashes/tree/663c2aeeffc308ac0cded59bd32f7c212adacfc2) | MIT | 2022 Paul Miller (https://paulmillr.com) |
| [katex 0.19.1](https://registry.npmjs.org/katex/-/katex-0.19.1.tgz) | [8000fbd4e2](https://github.com/KaTeX/KaTeX/tree/8000fbd4e29cca2c0cb1e88b745af3ed2f436b66) | MIT | 2013-2020 Khan Academy and other contributors |
| [markdown-it 15.0.3](https://registry.npmjs.org/markdown-it/-/markdown-it-15.0.3.tgz) | [a8c00d474e](https://github.com/markdown-it/markdown-it/tree/a8c00d474ec9b304fad9b71c16d6fa8b4909279e) | MIT | 2014 Vitaly Puzrin, Alex Kocharin. |
| [pele 1.13.0](https://registry.npmjs.org/pele/-/pele-1.13.0.tgz) | [1.13.0](https://github.com/obsidianmd/pele/tree/1.13.0) | [MIT + icon ISC](#pele) | 2026 kepano; 2026 Lucide Icons and Contributors |
| [pinia 4.1.0](https://registry.npmjs.org/pinia/-/pinia-4.1.0.tgz) | [v4.1.0](https://github.com/vuejs/pinia/tree/v4.1.0) | MIT | 2019-present Eduardo San Martin Morote |
| [shiki 4.5.0](https://registry.npmjs.org/shiki/-/shiki-4.5.0.tgz) | [v4.5.0](https://github.com/shikijs/shiki/tree/v4.5.0) | MIT | 2021 Pine Wu; 2023 Anthony Fu &lt;https://github.com/antfu&gt; |
| [vue 3.5.44](https://registry.npmjs.org/vue/-/vue-3.5.44.tgz) | [v3.5.44](https://github.com/vuejs/core/tree/v3.5.44) | MIT | 2018-present, Yuxi (Evan) You |
| [vue-i18n 11.4.25](https://registry.npmjs.org/vue-i18n/-/vue-i18n-11.4.25.tgz) | [v11.4.25](https://github.com/intlify/vue-i18n/tree/v11.4.25) | MIT | 2020 kazuya kawaguchi |
| [@eslint/js 10.0.1](https://registry.npmjs.org/@eslint/js/-/js-10.0.1.tgz) † | [84fb885d49](https://github.com/eslint/eslint/tree/84fb885d49ac810e79a9491276b4828b53d913e5) | MIT | OpenJS Foundation and other contributors, &lt;www.openjsf.org&gt; |
| [@types/markdown-it 14.2.0](https://registry.npmjs.org/@types/markdown-it/-/markdown-it-14.2.0.tgz) † | in package / 包内 | MIT | Microsoft Corporation. |
| [@types/node 26.6.6](https://registry.npmjs.org/@types/node/-/node-26.6.6.tgz) † | in package / 包内 | MIT | Microsoft Corporation. |
| [@vitejs/plugin-vue 6.0.10](https://registry.npmjs.org/@vitejs/plugin-vue/-/plugin-vue-6.0.10.tgz) † | [plugin-vue](https://github.com/vitejs/vite-plugin-vue/tree/plugin-vue@6.0.10) | MIT | 2019-present, Yuxi (Evan) You and Vite contributors |
| [@vue/test-utils 2.5.1](https://registry.npmjs.org/@vue/test-utils/-/test-utils-2.5.1.tgz) † | [v2.5.1](https://github.com/vuejs/test-utils/tree/v2.5.1) | MIT | 2021-present vuejs |
| [eslint 10.13.0](https://registry.npmjs.org/eslint/-/eslint-10.13.0.tgz) † | [4637f9827a](https://github.com/eslint/eslint/tree/4637f9827a1ba137498eaee70957850621082815) | MIT | OpenJS Foundation and other contributors, &lt;www.openjsf.org&gt; |
| [eslint-plugin-vue 10.12.0](https://registry.npmjs.org/eslint-plugin-vue/-/eslint-plugin-vue-10.12.0.tgz) † | [f2a0cb56c4](https://github.com/vuejs/eslint-plugin-vue/tree/f2a0cb56c4778487b6b182fe4be5817f858990e7) | MIT | 2017 Toru Nagashima |
| [globals 17.13.0](https://registry.npmjs.org/globals/-/globals-17.13.0.tgz) † | [ce512bc194](https://github.com/sindresorhus/globals/tree/ce512bc1949f918ad6c17cc864a63ab6b077764f) | MIT | Sindre Sorhus &lt;sindresorhus@gmail.com&gt; (https://sindresorhus.com) |
| [happy-dom 21.0.4](https://registry.npmjs.org/happy-dom/-/happy-dom-21.0.4.tgz) † | [fd163520b7](https://github.com/capricorn86/happy-dom/tree/fd163520b74d9fa146be91f7b4e4f46d6cccbe13) | MIT | 2019 David Ortner (capricorn86) |
| [mathjax-full 3.2.2](https://registry.npmjs.org/mathjax-full/-/mathjax-full-3.2.2.tgz) † | [ad8f5c21cb](https://github.com/mathjax/Mathjax-src/tree/ad8f5c21cb810236551da8c6512ba733e67357ee) | [Apache-2.0](#apache-20) | 2009–2022 The MathJax Consortium; 2018–2022 Omar Al-Ithawi and The MathJax Consortium |
| [playwright-core 1.64.1](https://registry.npmjs.org/playwright-core/-/playwright-core-1.64.1.tgz) † | [cfe490d941](https://github.com/microsoft/playwright/tree/cfe490d941f992655948eee8fd4fd94e1c4234bf) | Apache-2.0 | Microsoft Corporation; 2017 Google Inc. |
| [prettier 3.9.10](https://registry.npmjs.org/prettier/-/prettier-3.9.10.tgz) † | [bd676aae6a](https://github.com/prettier/prettier/tree/bd676aae6a3805672a21d02198e5d17c9cb1a97b) | MIT | James Long and contributors |
| [typescript 6.0.3](https://registry.npmjs.org/typescript/-/typescript-6.0.3.tgz) † | [050880ce59](https://github.com/microsoft/TypeScript/tree/050880ce59e30b356b686bd3144efe24f875ebc8) | Apache-2.0 | Microsoft Corporation |
| [typescript-eslint 8.72.1](https://registry.npmjs.org/typescript-eslint/-/typescript-eslint-8.72.1.tgz) † | [v8.72.1](https://github.com/typescript-eslint/typescript-eslint/tree/v8.72.1) | MIT | 2019 typescript-eslint and other contributors |
| [vite 8.3.5](https://registry.npmjs.org/vite/-/vite-8.3.5.tgz) † | [v8.3.5](https://github.com/vitejs/vite/tree/v8.3.5) | MIT | 2019-present, VoidZero Inc. and Vite contributors |
| [vitest 5.0.5](https://registry.npmjs.org/vitest/-/vitest-5.0.5.tgz) † | [v5.0.5](https://github.com/vitest-dev/vitest/tree/v5.0.5) | MIT | 2021-Present VoidZero Inc. and Vitest contributors |
| [vue-tsc 3.3.13](https://registry.npmjs.org/vue-tsc/-/vue-tsc-3.3.13.tgz) † | [f2d92d3f1c](https://github.com/vuejs/language-tools/tree/f2d92d3f1cb5513268fff358993f163e78d4821a) | MIT | 2021-present Johnson Chu |

## BSD-3-Clause

subtle 2.6.1 · `src/lib.rs`: Copyright (c) 2016-2018 isis lovecruft, Henry de Valence

subtle 2.6.1 · `LICENSE`

```text
Copyright (c) 2016-2017 Isis Agora Lovecruft, Henry de Valence. All rights reserved.
Copyright (c) 2016-2024 Isis Agora Lovecruft. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

1. Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.

2. Redistributions in binary form must reproduce the above copyright
notice, this list of conditions and the following disclaimer in the
documentation and/or other materials provided with the distribution.

3. Neither the name of the copyright holder nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## Apache-2.0

MathJax (`mathjax-full` 3.2.2) · TeX → SVG, bundled for Web and GUI / Web 和 GUI 内嵌的 TeX → SVG 渲染器

```text
Copyright (c) 2009-2022 The MathJax Consortium
Copyright (c) 2017-2022 The MathJax Consortium
Copyright (c) 2018-2022 Omar Al-Ithawi and The MathJax Consortium
Copyright (c) 2018-2022 The MathJax Consortium
Copyright (c) 2019-2022 The MathJax Consortium
Copyright (c) 2020-2022 MathJax Consortium
Copyright (c) 2020-2022 The MathJax Consortium
Copyright (c) 2021-2022 MathJax Consortium
Copyright (c) 2021-2022 The MathJax Consortium
Copyright (c) 2022 The MathJax Consortium
Copyright (c) 2022-2022 The MathJax Consortium
```

`mathjax-full` 3.2.2 · `LICENSE`

```text
                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
```

## pele

[pele 1.13.0 · LICENSE](https://github.com/obsidianmd/pele/blob/1.13.0/LICENSE)

```text
MIT License

Copyright (c) 2026 kepano

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

---

The reset icon of the zoom controls is "rotate-ccw" from Lucide v1.14.0
(https://lucide.dev), under the ISC License:

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
```

## LGPLv3

[GNU LGPLv3](https://www.gnu.org/licenses/lgpl-3.0.txt) · [GNU GPLv3](../LICENSE)

```text
                   GNU LESSER GENERAL PUBLIC LICENSE
                       Version 3, 29 June 2007

 Copyright (C) 2007 Free Software Foundation, Inc. <https://fsf.org/>
 Everyone is permitted to copy and distribute verbatim copies
 of this license document, but changing it is not allowed.


  This version of the GNU Lesser General Public License incorporates
the terms and conditions of version 3 of the GNU General Public
License, supplemented by the additional permissions listed below.

  0. Additional Definitions.

  As used herein, "this License" refers to version 3 of the GNU Lesser
General Public License, and the "GNU GPL" refers to version 3 of the GNU
General Public License.

  "The Library" refers to a covered work governed by this License,
other than an Application or a Combined Work as defined below.

  An "Application" is any work that makes use of an interface provided
by the Library, but which is not otherwise based on the Library.
Defining a subclass of a class defined by the Library is deemed a mode
of using an interface provided by the Library.

  A "Combined Work" is a work produced by combining or linking an
Application with the Library.  The particular version of the Library
with which the Combined Work was made is also called the "Linked
Version".

  The "Minimal Corresponding Source" for a Combined Work means the
Corresponding Source for the Combined Work, excluding any source code
for portions of the Combined Work that, considered in isolation, are
based on the Application, and not on the Linked Version.

  The "Corresponding Application Code" for a Combined Work means the
object code and/or source code for the Application, including any data
and utility programs needed for reproducing the Combined Work from the
Application, but excluding the System Libraries of the Combined Work.

  1. Exception to Section 3 of the GNU GPL.

  You may convey a covered work under sections 3 and 4 of this License
without being bound by section 3 of the GNU GPL.

  2. Conveying Modified Versions.

  If you modify a copy of the Library, and, in your modifications, a
facility refers to a function or data to be supplied by an Application
that uses the facility (other than as an argument passed when the
facility is invoked), then you may convey a copy of the modified
version:

   a) under this License, provided that you make a good faith effort to
   ensure that, in the event an Application does not supply the
   function or data, the facility still operates, and performs
   whatever part of its purpose remains meaningful, or

   b) under the GNU GPL, with none of the additional permissions of
   this License applicable to that copy.

  3. Object Code Incorporating Material from Library Header Files.

  The object code form of an Application may incorporate material from
a header file that is part of the Library.  You may convey such object
code under terms of your choice, provided that, if the incorporated
material is not limited to numerical parameters, data structure
layouts and accessors, or small macros, inline functions and templates
(ten or fewer lines in length), you do both of the following:

   a) Give prominent notice with each copy of the object code that the
   Library is used in it and that the Library and its use are
   covered by this License.

   b) Accompany the object code with a copy of the GNU GPL and this license
   document.

  4. Combined Works.

  You may convey a Combined Work under terms of your choice that,
taken together, effectively do not restrict modification of the
portions of the Library contained in the Combined Work and reverse
engineering for debugging such modifications, if you also do each of
the following:

   a) Give prominent notice with each copy of the Combined Work that
   the Library is used in it and that the Library and its use are
   covered by this License.

   b) Accompany the Combined Work with a copy of the GNU GPL and this license
   document.

   c) For a Combined Work that displays copyright notices during
   execution, include the copyright notice for the Library among
   these notices, as well as a reference directing the user to the
   copies of the GNU GPL and this license document.

   d) Do one of the following:

       0) Convey the Minimal Corresponding Source under the terms of this
       License, and the Corresponding Application Code in a form
       suitable for, and under terms that permit, the user to
       recombine or relink the Application with a modified version of
       the Linked Version to produce a modified Combined Work, in the
       manner specified by section 6 of the GNU GPL for conveying
       Corresponding Source.

       1) Use a suitable shared library mechanism for linking with the
       Library.  A suitable mechanism is one that (a) uses at run time
       a copy of the Library already present on the user's computer
       system, and (b) will operate properly with a modified version
       of the Library that is interface-compatible with the Linked
       Version.

   e) Provide Installation Information, but only if you would otherwise
   be required to provide such information under section 6 of the
   GNU GPL, and only to the extent that such information is
   necessary to install and execute a modified version of the
   Combined Work produced by recombining or relinking the
   Application with a modified version of the Linked Version. (If
   you use option 4d0, the Installation Information must accompany
   the Minimal Corresponding Source and Corresponding Application
   Code. If you use option 4d1, you must provide the Installation
   Information in the manner specified by section 6 of the GNU GPL
   for conveying Corresponding Source.)

  5. Combined Libraries.

  You may place library facilities that are a work based on the
Library side by side in a single library together with other library
facilities that are not Applications and are not covered by this
License, and convey such a combined library under terms of your
choice, if you do both of the following:

   a) Accompany the combined library with a copy of the same work based
   on the Library, uncombined with any other library facilities,
   conveyed under the terms of this License.

   b) Give prominent notice with the combined library that part of it
   is a work based on the Library, and explaining where to find the
   accompanying uncombined form of the same work.

  6. Revised Versions of the GNU Lesser General Public License.

  The Free Software Foundation may publish revised and/or new versions
of the GNU Lesser General Public License from time to time. Such new
versions will be similar in spirit to the present version, but may
differ in detail to address new problems or concerns.

  Each version is given a distinguishing version number. If the
Library as you received it specifies that a certain numbered version
of the GNU Lesser General Public License "or any later version"
applies to it, you have the option of following the terms and
conditions either of that published version or of any later version
published by the Free Software Foundation. If the Library as you
received it does not specify a version number of the GNU Lesser
General Public License, you may choose any version of the GNU Lesser
General Public License ever published by the Free Software Foundation.

  If the Library as you received it specifies that a proxy can decide
whether future versions of the GNU Lesser General Public License shall
apply, that proxy's public statement of acceptance of any version is
permanent authorization for you to choose that version for the
Library.
```
