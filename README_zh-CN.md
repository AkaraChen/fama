# Fama

中文 | [English](./README.md)

**一条命令。所有语言。零配置。**

## 安装

**macOS / Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/AkaraChen/fama/master/install.sh | sh
```

**Windows**

从 [Releases](https://github.com/AkaraChen/fama/releases) 下载，解压 `fama.exe`，并添加到 PATH。

## 理念

Fama 的存在是因为代码格式化应该是无感知的。

你不应该花时间配置格式化工具。你不应该争论 Tab 还是空格。你不应该为不同语言维护不同的设置。你不应该在多台机器之间同步 IDE 配置。

你应该写代码，运行 `fama`，然后继续工作。

## 它能做什么

```
fama
```

就这样。在任何项目中运行它。它会格式化它理解的所有内容，并保持其他内容不变。

## 为什么存在

每个格式化工具都有自己的配置文件。每个 IDE 都有自己的设置。每个团队都有自己的风格指南。每个新项目都需要设置。

这是浪费。

Fama 帮你做决定，所以你不必做。它选择合理的默认值并普遍应用。不需要 `.pretierrc`。不需要 `settings.json`。不需要争论分号。

## 原则

**约定优于配置。** 只有一种风格。它有效。使用它。

**通用。** 一个工具格式化 60+ 种语言：JavaScript、TypeScript、JSX、TSX、JSON、JSONC、JSON5、CSS、SCSS、Less、Sass、HTML、Vue、Svelte、Astro、GraphQL、Jinja2、Twig、Nunjucks、Mustache、Handlebars、Vento、YAML、TOML、KDL、Markdown、MDX (`.mdx`)、Jupyter (`.ipynb`)、LaTeX、BibTeX、Typst、Rust、Python、Lua、Ruby、PHP、Shell、Fish、Nushell、Go、Zig、HCL、Starlark/Bazel、CUE、Jsonnet、Rego、Dockerfile、SQL、XML、Kotlin、Dart、Scala、Nix、Nickel、OpenSCAD、CMake、Meson、Just、R、Elixir、Crystal、QML、Mojo、Bicep、V、WGSL、Swift、C、C++、C#、VB.NET、Objective-C、Java、Protobuf、CUDA、HLSL、Metal、GLSL、SystemVerilog/Verilog、GDScript、Solidity、Gleam、Prisma、Cairo 和 Move。到处都是相同的命令。

**快速。** 格式化永远不应该是你等待的东西。

**小巧。** 单个静态二进制承载内置 formatter——运行时不需要安装任何工具链。process mode 的语言也可以依赖宿主机已安装的 formatter CLI，例如 Kotlin 使用 `ktfmt-worker`/`ktfmt`、Scala 使用 `scalafmt`、R 使用 `air`、Elixir 使用 `mix`、Solidity 使用 `forge`、Gleam 使用 `gleam`、Prisma 使用 `prisma-fmt`、Just 使用 `just`、Cairo 使用 `cairo-format`、Move 使用 `movefmt`、Nushell 使用 `nufmt`、Fish 使用 `fish_indent`、Meson 使用 `meson`、Crystal 使用 `crystal`、QML 使用 `qmlformat`、Mojo 使用 `mojo`、Bicep 使用 `bicep`、V 使用 `v`——内置的 `ktfmt-worker` native image 可带来最快的 Kotlin 体验。放在你的 PATH 里就能工作。随时可以通过再次运行安装脚本更新。

**安静。** 它格式化改变的内容并告诉你它做了什么。仅此而已。

## 使用方法

```bash
# 格式化所有内容
fama

# 格式化特定文件
fama "src/**/*.ts"

# 为需要的工具导出设置
fama --export
```

## Fama 风格

- Tab 用于缩进
- 80 字符行宽
- 双引号
- 尾随逗号
- 分号

这是不可协商的。这就是重点。

## 配置选项

Fama 使用适用于所有格式化工具的统一配置。以下是支持的完整选项列表以及哪些语言支持它们：

### 核心选项

| 选项           | 默认值  | 描述                             |
| -------------- | ------- | -------------------------------- |
| `indent_style` | `Tabs`  | 缩进风格：`Tabs` 或 `Spaces`     |
| `indent_width` | `4`     | 每个缩进级别的空格数（使用空格时）|
| `line_width`   | `80`    | 最大行长度                       |
| `line_ending`  | `Lf`    | 换行符：`Lf` 或 `Crlf`           |

### 语言特定选项

| 选项             | 默认值     | 描述                                         | 语言                                                 |
| ---------------- | ---------- | -------------------------------------------- | ---------------------------------------------------- |
| `quote_style`    | `Double`   | 引号偏好：`Single` 或 `Double`               | JavaScript, TypeScript, Python, Lua, CSS, SCSS, PHP |
| `trailing_comma` | `All`      | 尾随逗号风格：`All` 或 `None`                | JavaScript, TypeScript, JSON, PHP                   |
| `semicolons`     | `Always`   | 分号使用：`Always` 或 `AsNeeded`             | JavaScript, TypeScript                              |
| `bracket_spacing`| `true`     | 对象括号内的空格                             | JavaScript, TypeScript                              |
| `brace_style`    | `SameLine` | 大括号风格：`SameLine` (K&R) 或 `NewLine` (Allman) | CSS, SCSS, C 系列                              |

### 语言支持矩阵

| 语言            | 格式化工具   | 核心选项 | 引号 | 尾随逗号 | 分号 | 括号间距 | 备注                             |
| --------------- | ------------ | -------- | ---- | -------- | ---- | -------- | --------------------------------- |
| **JavaScript**  | oxc_formatter | ✅       | ✅   | ✅       | ✅   | ✅       | 包括 JSX 及内置 import 排序       |
| **TypeScript**  | oxc_formatter | ✅       | ✅   | ✅       | ✅   | ✅       | 包括 TSX 及内置 import 排序       |
| **JSON**        | oxc_formatter_json | ✅  | ❌   | ❌       | N/A  | N/A      | 允许注释                          |
| **JSONC**       | oxc_formatter_json | ✅  | ❌   | ✅       | N/A  | N/A      | 支持注释与尾随逗号                |
| **JSON5**       | oxc_formatter_json | ✅  | ✅   | ✅       | N/A  | ✅       | 原生 `oxc_formatter_json`（`Json5`） |
| **Jupyter**     | dprint-jupyter | ✅*    | N/A  | N/A      | N/A  | N/A      | `.ipynb` 代码块自动路由回 Fama 各语言格式化器 |
| **HTML**        | oxc_formatter_htmlish | ✅ | N/A | N/A     | N/A  | N/A      |                                   |
| **Astro / Vue / Svelte** | markup_fmt + oxc_formatter_*（Sass 由 Malva 处理） | ✅ | ✅ | ✅ | ✅ | ✅ | 原生 `.astro`/`.vue`/`.svelte`，支持嵌入式 JS/TS/CSS/SCSS/Less/Sass 格式化 |
| **GraphQL**     | oxc_formatter_graphql | ✅ | N/A | N/A     | N/A  | ✅       |                                   |
| **CSS / SCSS / Less / Sass** | oxc_formatter_css（`.sass` 由 Malva 处理） | ✅ | ✅ | ✅ | N/A | N/A | `oxc_formatter_css` 处理 CSS/SCSS/Less；`malva` 仅保留缩进语法 `.sass` |
| **Markdown**    | oxc_formatter_markdown | ✅ | ✅ | N/A     | N/A  | N/A      |                                   |
| **MDX**         | markdown-rs + oxc_formatter_* | ✅ | ✅ | ✅ | ✅ | ✅ | 原生 `.mdx`（Markdown、JSX/ESM、YAML/TOML frontmatter） |
| **YAML**        | oxc_formatter_yaml | ✅  | ✅   | ✅       | N/A  | ✅       |                                   |
| **Dockerfile**  | dprint       | ✅       | N/A  | N/A      | N/A  | N/A      |                                   |
| **TOML**        | oxc_formatter_toml | ✅  | N/A  | ✅       | N/A  | N/A      |                                   |
| **Rust**        | rustfmt      | ✅       | N/A  | N/A      | N/A  | N/A      | 使用 rustfmt 配置环境变量        |
| **Python**      | Ruff         | ✅       | ✅   | N/A      | N/A  | N/A      |                                   |
| **Lua**         | StyLua       | ✅       | ✅   | N/A      | N/A  | N/A      |                                   |
| **PHP**         | Mago         | ✅       | ✅   | ✅       | ✅   | N/A      |                                   |
| **Ruby**        | rubyfmt      | ❌       | ❌   | ❌       | ❌   | ❌       | 嵌入式 Ruby，无配置              |
| **Shell**       | goffi        | ✅*      | N/A  | N/A      | N/A  | N/A      | *仅 indent_style, indent_width   |
| **Go**          | goffi        | ❌       | ❌   | ❌       | ❌   | ❌       | 使用 gofmt 默认值（tabs）        |
| **HCL**         | goffi        | ❌       | ❌   | ❌       | ❌   | ❌       | 使用 hclwrite 默认值（2 空格）   |
| **Zig**         | dprint-zig   | ❌       | ❌   | ❌       | ❌   | ❌       | 通过 dprint WASM（`dprint-plugin-zig`，`.zig` / `.zon`） |
| **SQL**         | sqruff       | ✅       | N/A  | N/A      | N/A  | N/A      | 关键字大写                        |
| **XML**         | quick-xml    | ✅       | N/A  | N/A      | N/A  | N/A      |                                   |
| **Kotlin**      | ktfmt（worker） | ✅*  | N/A  | N/A      | N/A  | N/A      | *在支持的范围内读取生成的 `.editorconfig`；推荐常驻 `ktfmt-worker`，或 PATH 中的 `ktfmt` CLI |
| **Scala**       | scalafmt     | ✅*     | N/A  | N/A      | N/A  | N/A      | *仅 maxColumn、缩进；官方 native 二进制；用空格（scalafmt 无 tab 模式） |
| **Nix**         | alejandra    | ❌       | N/A  | N/A      | N/A  | N/A      | alejandra 固定风格                |
| **CMake**       | cmakefmt     | ❌       | N/A  | N/A      | N/A  | N/A      | cmakefmt 默认风格                 |
| **R**           | Air          | ✅*     | N/A  | N/A      | N/A  | N/A      | *缩进、行宽、换行经由生成的 `air.toml`；需要宿主 `air` 二进制 |
| **Elixir**      | mix format   | ✅*     | N/A  | N/A      | N/A  | N/A      | *line_length 经由生成的 `.formatter.exs`；需要 PATH 中的 Elixir |
| **Dart**        | dart_style   | ✅*     | N/A  | N/A      | N/A  | N/A      | *仅 line_width, line_ending；Linux/macOS ARM64 使用原生 `medz/dartc` AOT 静态库（多核批处理），Windows 等平台回退至 WASM（`dart2wasm` + `wasmtime`） |
| **C/C++**       | clang-format | ✅       | N/A  | N/A      | N/A  | N/A      | 通过 WASM                         |
| **C#**          | CSharpier    | ✅*      | N/A  | N/A      | N/A  | N/A      | 通过 dprint WASM（`dprint-plugin-csharpier`） |
| **VB.NET**      | Roslyn       | ✅*      | N/A  | N/A      | N/A  | N/A      | 通过 dprint WASM（`dprint-plugin-roslyn`） |
| **Objective-C** | clang-format | ✅       | N/A  | N/A      | N/A  | N/A      | 通过 WASM                         |
| **Java**        | clang-format | ✅       | N/A  | N/A      | N/A  | N/A      | 通过 WASM                         |
| **Protobuf**    | clang-format | ✅       | N/A  | N/A      | N/A  | N/A      | 通过 WASM                         |
| **CUDA**        | clang-format | ✅       | N/A  | N/A      | N/A  | N/A      | 通过 WASM（`.cu`, `.cuh`）        |
| **HLSL / GLSL / Metal** | clang-format | ✅ | N/A  | N/A      | N/A  | N/A      | 通过 WASM（`.hlsl`, `.glsl`, `.vert`, `.frag`, `.comp`, `.metal` 等） |
| **SystemVerilog / Verilog** | clang-format | ✅ | N/A | N/A  | N/A  | N/A      | 通过 WASM；`.v` 支持内容消歧       |
| **Starlark / Bazel** | goffi   | ❌       | ❌   | ❌       | ❌   | ❌       | 使用 `buildifier` 默认值（`BUILD`, `WORKSPACE`, `MODULE.bazel`, `.bzl`, `.star`） |
| **CUE**         | goffi        | ✅*      | N/A  | N/A      | N/A  | N/A      | *仅 `indent_style`, `indent_width`（`cue/format`） |
| **Jsonnet**     | goffi        | ✅*      | N/A  | N/A      | N/A  | N/A      | *仅 `indent_width`（`go-jsonnet`） |
| **Rego**        | goffi        | ❌       | ❌   | ❌       | ❌   | ❌       | 使用 `opa fmt` 默认值（支持 v1 与 v0） |
| **Nickel**      | topiary      | ✅*      | N/A  | N/A      | N/A  | N/A      | *仅 `indent_style`, `indent_width`（Topiary） |
| **OpenSCAD**    | topiary      | ✅*      | N/A  | N/A      | N/A  | N/A      | *仅 `indent_style`, `indent_width`（Topiary） |
| **Typst**       | typstyle     | ✅*      | N/A  | N/A      | N/A  | N/A      | *`indent_width`, `line_width`, `line_ending` |
| **模板语言**    | markup_fmt   | ✅       | N/A  | N/A      | N/A  | N/A      | Jinja2, Twig, Nunjucks, Mustache, Handlebars, Vento |
| **KDL**         | kdl          | ✅*      | N/A  | N/A      | N/A  | N/A      | *`indent_style`, `indent_width`   |
| **GDScript**    | gdck-format  | ✅*      | N/A  | N/A      | N/A  | N/A      | *`indent_style`, `indent_width`, `line_width` |
| **LaTeX / BibTeX** | tex-fmt   | ✅*      | N/A  | N/A      | N/A  | N/A      | *`indent_style`, `indent_width`, `line_width`；`.cls` 支持内容消歧 |
| **Solidity**    | forge fmt    | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `forge` 或 `FAMA_FORGE_PATH` |
| **Gleam**       | gleam format | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `gleam` 或 `FAMA_GLEAM_PATH` |
| **Prisma**      | prisma-fmt   | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `prisma-fmt` 或 `FAMA_PRISMA_FMT_PATH` |
| **Just**        | just --fmt   | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `just` 或 `FAMA_JUST_PATH` |
| **Cairo**       | cairo-format | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `cairo-format` 或 `FAMA_CAIRO_FORMAT_PATH` |
| **Move**        | movefmt      | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `movefmt` 或 `FAMA_MOVEFMT_PATH` |
| **Nushell**     | nufmt        | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `nufmt` 或 `FAMA_NUFMT_PATH` |
| **Fish**        | fish_indent  | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；需要宿主机 `fish_indent` 或 `FAMA_FISH_INDENT_PATH` |
| **Meson**       | meson format | ❌       | N/A  | N/A      | N/A  | N/A      | process mode（`meson.build`、`meson.options`、`meson_options.txt`）；需要宿主机 `meson` >= 1.5 或 `FAMA_MESON_PATH` |
| **Crystal**     | crystal tool format | ❌ | N/A | N/A     | N/A  | N/A      | process mode；需要宿主机 `crystal` 或 `FAMA_CRYSTAL_PATH` |
| **QML**         | qmlformat    | ✅*      | N/A  | N/A      | N/A  | N/A      | *`indent_style`, `indent_width`, `line_ending`；process mode；需要宿主机 `qmlformat` 或 `FAMA_QMLFORMAT_PATH` |
| **Mojo**        | mojo format  | ✅*      | N/A  | N/A      | N/A  | N/A      | *`line_width`（`.mojo`, `.🔥`）；process mode；需要宿主机 `mojo` 或 `FAMA_MOJO_PATH` |
| **Bicep**       | bicep format | ✅*      | N/A  | N/A      | N/A  | N/A      | *`indent_style`, `indent_width`, `line_ending`（`.bicep`, `.bicepparam`）；process mode；需要宿主机 `bicep` 或 `FAMA_BICEP_PATH` |
| **V**           | v fmt        | ❌       | N/A  | N/A      | N/A  | N/A      | process mode；`.v` 支持与 Verilog/Coq 内容消歧；需要宿主机 `v` 或 `FAMA_V_PATH` |
| **WGSL**        | wgsl-formatter | ✅     | N/A  | N/A      | N/A  | N/A      | wgsl-analyzer 原生 crate          |
| **Swift**       | swift-format | ✅*    | N/A  | N/A      | N/A  | N/A      | *缩进、行宽经生成的配置 JSON 传入，行尾由宿主处理；通过 WASM（SwiftWasm + wasmtime） |

### 关于硬编码风格的说明

某些格式化工具使用无法配置的硬编码风格：

- **Go**: 使用 `gofmt` 默认值（tab 用于缩进）
- **HCL**: 使用 `hclwrite` 默认值（2 空格）
- **Starlark / Bazel**: 使用 `buildifier` 固定规范风格
- **Rego**: 使用 `opa fmt` 固定规范风格
- **Nix**: 使用 alejandra 固定的主观风格
- **CMake**: 使用 cmakefmt 默认风格（命令小写、规范关键字大写）
- **Scala**: scalafmt 无 tab 模式——Scala 固定用 4 空格缩进（即使 fama 默认是 tab）；maxColumn 与缩进宽度跟随 fama 配置
- **Kotlin**: 使用 kotlinlang 风格的 ktfmt；可选的 `ktfmt-worker` native image 可大幅加速大型仓库（见 `ktfmt-worker/README.md`）
- **Dart**: 使用 `dart_style` 并应用 fama 的 `line_width` 与 `line_ending` 设置；Linux（`x64`/`arm64` GNU）与 macOS（`arm64`）链接原生 `medz/dartc` AOT 静态库（支持多核 `Isolate.run` 批处理），Windows 等其他平台回退至进程内 `dart2wasm` WASM 模块
- **Swift**: 使用 Apple 官方 swift-format（603.0.0，零补丁），缩进与行宽经生成的配置 JSON 传入；swift-format 无行尾开关，`line_ending` 由宿主侧处理；以 WASM 模块在进程内运行
- **Zig**: 使用 Zig 内置格式化工具的默认风格
- **Ruby**: 使用嵌入的 `rubyfmt` 固定风格
- **Solidity / Gleam / Prisma / Just / Cairo / Move / Nushell / Fish / Meson / Crystal / QML / Mojo / Bicep / V**: process mode 格式化器，调用各生态官方 CLI（无风格开关的工具使用官方默认风格，`qmlformat`、`mojo format` 与 `bicep format` 会传递支持的 fama 配置项）

### 配置导出

Fama 可以为需要的工具生成配置文件：

```bash
fama --export
```

这会生成：

- `.editorconfig` - 编辑器无关的配置，也会被 `ktfmt` 这类 process-mode formatter 使用
- `rustfmt.toml` - Rust 特定的格式化规则

---

## 为什么叫 "Fama"？

```plaintext
format
   ↓     太长了，程序员很懒
  fmt
   ↓     还是太冷，需要些元音
famata
   ↓     等等，这又太长了
 fama
   ↓
  :)
```
