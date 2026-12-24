# tt

用 Rust 写的轻量终端 Agent，面向 macOS 和 Linux。模型通过远程 Responses API 运行。界面用 crossterm，网络使用 libcurl，会话按工作目录保存在本地。空闲时阻塞等待终端输入，只有执行任务时才启动工作线程。

## 安装已发布版本

支持 macOS Apple Silicon 和 Linux x86_64（需要兼容的 glibc 和 libcurl）。私有仓库需要先用有读取权限的账号登录 GitHub CLI（`gh auth login`）。在 Bash 或 Zsh 中运行以下命令安装最新正式版。

```bash
bash <(curl -fsSL -H @<(gh auth token -h github.com | sed 's/^/Authorization: Bearer /') -H 'Accept: application/vnd.github.raw+json' https://api.github.com/repos/bigoldcat123/tt/contents/install.sh)
```

指定版本时，在命令末尾加上空格和 `v0.1.0`。已有源码时直接运行 `./install.sh`。默认安装最新正式版，指定版本可用 `./install.sh v0.1.0`。脚本校验 SHA256 并试运行后替换 `~/.local/bin/tt`，可用 `TT_INSTALL_DIR` 修改目录。若目录尚未加入 PATH，可运行 `export PATH="$HOME/.local/bin:$PATH"`。运行 `tt --help` 验证安装，再按下文配置环境变量，使用 `tt .` 启动。

## 构建和运行

需要较新的 Rust 工具链。macOS 使用系统 libcurl，Linux 建议安装 pkg-config、libcurl 和 OpenSSL 开发包。可以在性能较好的机器上编译，再将二进制复制到相同系统和架构且具备兼容动态库的设备。

```sh
cargo build --locked --release
```

在 zsh 或 bash 中启动，密钥采用隐藏输入。把最后的点换成目标项目路径即可切换工作目录。

```sh
export OPENAI_BASE_URL=https://api.openai.com/v1
export OPENAI_MODEL=gpt-5-mini
printf 'API Key > '
read -rs OPENAI_API_KEY
echo
export OPENAI_API_KEY
./target/release/tt .
unset OPENAI_API_KEY
```

只向配置的服务发送 Responses 请求。可以传入 API 根地址或完整的 `/responses` 地址。如果填入了 `/chat/completions`，程序会将结尾替换为 `/responses`。所有工具都使用 Responses API 的标准函数调用，模型和网关无需支持原生 Shell 或 Skills。请选择可信的服务和 HTTPS 地址。

## 操作

| 快捷键或命令 | 功能 |
| --- | --- |
| Ctrl+O | 切换压缩模式（默认）和完整模式，运行中也可切换 |
| Shift+Tab | 在输入框中循环切换推理强度，底栏显示当前档位 |
| 鼠标左键拖选 | 高亮可见文本，松开后自动复制到系统剪贴板，底栏提示复制结果 |
| Ctrl+V | 粘贴剪贴板中的截图、单张或多张图片 |
| Backspace、Delete | 删除光标前、后的文字或整张图片 |
| Enter、Ctrl+J | 发送、换行。支持粘贴多行文本 |
| ←、→、Home、End、Ctrl+U | 编辑、跳转到开头或末尾、清空输入 |
| Ctrl+N 或 `/new` | 新建对话 |
| Ctrl+L 或 `/sessions` | 打开对话列表，按 ↑↓ 选择、Enter 打开 |
| `/skills [关键词]` | 列出当前工作目录的 skill，按名称、简介或路径筛选 |
| `/help` | 查看快捷键 |
| 鼠标滚轮 | 上下滚动对话历史或审批内容，每次 3 行 |
| PgUp、PgDn | 按页滚动历史消息或审批内容 |
| `/approval` | 查看当前工作目录的工具权限 |
| `/approval on`、`/approval off` | 开启确认、恢复完全访问 |
| y、n | 开启确认后，允许或拒绝当前操作 |
| Esc | 停止本轮任务、关闭面板或回到底部 |
| Ctrl+C、`/quit` | 空闲时退出，任务运行时 Ctrl+C 取消任务 |

压缩模式每轮只用一行显示当前操作、耗时和工具调用次数，思考时在同一行实时滚动显示摘要或思考过程，超出行宽只保留最新内容。回答在进度行下方实时显示。如果后续继续调用工具，先前的中间回复会自动折叠。按 Ctrl+O 可随时查看完整过程，再按一次恢复压缩。切换对话保留当前模式，重启后默认压缩。

等待响应、生成回复或执行工具时，可以继续编辑消息、换行和粘贴图片。**按 Enter 发送新消息会打断当前任务**，模型会结合原对话和新消息重新回答。只输入或按空回车不会打断。按 Esc 或 Ctrl+C 可单独停止任务，保留未发送的草稿。

已显示的半截回复会在本地标为「未完成」，不会发给模型。已执行的工具操作不会回滚。工具确认面板打开时，按 y 或 n 处理确认，或按 Esc 取消本轮后继续输入。

tt 默认通过 `reasoning.summary: "auto"` 请求思考摘要。模型返回摘要时，完整模式会在答复上方单独显示，并随会话保存。支持流式摘要的网关会实时更新内容，仅在响应完成时返回摘要的网关会一次性显示。没有摘要时，如果网关返回了 `reasoning_content`，tt 会将其显示为「思考过程」并随会话保存。两者都没有时直接显示答复。

若网关通过 HTTP 400、403 或 422 明确拒绝摘要参数，tt 会在尚未输出内容时去掉该参数重试一次，本次运行内后续请求也会省略该参数。

启动时推理强度默认为 `medium`（中等）。空闲时按 Shift+Tab 按 `low`（低）→ `medium`（中等）→ `high`（高）→ `low` 循环切换。切换对话时保留当前档位，重启后恢复默认值。每轮任务的所有请求都通过 `reasoning.effort` 发送该档位，请使用支持相应档位的模型和网关。

拖选可跨行或反向进行。复制时保留原文换行和缩进，自动拼接终端折行的内容。单击或仅选中空白不会覆盖剪贴板。macOS 使用系统自带的 `pbcopy`，Linux 的 Wayland 需安装 wl-clipboard，X11 需安装 xclip。远程运行时使用运行 tt 的机器上的剪贴板。

## 工作目录中的 skill

tt 只在选定工作目录的 `./.agents/` 下递归查找 `SKILL.md`，跳过符号链接。目录不存在时列表为空。tt 不会向上查找，也不会扫描用户目录或全局位置。

例如，在项目里创建 `.agents/skills/review/SKILL.md`，写入以下内容。

```markdown
---
name: review
description: 审查 Rust 代码改动
---
先检查修改涉及的边界条件，再列出缺少的测试。
```

输入 `/skills` 查看列表，或用 `/skills rust` 筛选。命令只在本地运行，每次都会重新扫描。文件头可省略，缺少 `name` 时使用所在目录名。

每轮开始时，tt 会刷新列表，将最多 200 个本地 skill 的名称、简介和 `SKILL.md` 相对路径写入请求的 `instructions`。可以直接说「用 review 检查这次改动」。模型通过 `read` 按需读取正文，读取结果会发给服务并进入对话历史。

## 粘贴图片

复制一张截图，或在 Finder / 文件管理器中选中多张图片后复制。回到 tt 按 **Ctrl+V**，看到 `[image][image]` 后输入问题并按 Enter。可以多次粘贴，使用方向键在图片之间插入文字，也可以只发送图片。按 Ctrl+U 清空草稿。

- macOS 通过系统自带的 osascript 和 AppKit 读取剪贴板。Linux 的 Wayland 需安装 wl-clipboard，X11 需安装 xclip。远程运行时，Ctrl+V 读取运行 tt 的机器上的剪贴板。
- 终端自己的粘贴快捷键（如 ⌘V）是否传递图片取决于终端。若终端发送的是文本，tt 会识别整段由本机图片路径或 file:// 地址组成的粘贴内容，支持换行、引号和转义空格。拖入文件时也需要终端把路径作为粘贴事件发送。其他文本按普通粘贴处理。
- 支持 PNG、JPEG、WebP 和静态 GIF。每条新消息最多粘贴 16 张，原始文件合计最多 16 MiB。历史图片不占本次粘贴额度。模型和网关需要支持 Responses 图片输入。
- 粘贴时将图片编码为 Base64 Data URL，保存在内存中的草稿里。发送后，轮次日志会保存每张图片的完整内容，重复发送同一张图片也会增加日志大小。
- 每次请求都会发送此对话的全部历史图片。请留意截图中可能包含的隐私信息。

## 工作目录和数据

默认工作目录为启动目录。相同目录下的所有对话共享磁盘文件，每个对话有独立的历史。启动时打开最近修改的对话。若它已被别的终端锁定，自动新建对话。

启动时，tt 会在选定的工作目录下创建隐藏目录 `.tt/`。工作目录需要可写。移动项目时一起移动这个目录，就能继续使用原来的会话。

| 相对路径 | 用途 |
| --- | --- |
| `.tt/<时间戳>.jsonl` | 每个对话一个文件，包含消息、工具摘要和图片占位符 `[image]` |
| `.tt/events/<会话编号>/<轮次编号>.jsonl` | 每轮的用户输入、模型输出和工具结果，每行一个 Responses API item |
| `.tt/require-approval` | 开启工具确认时存在 |
| `.tt/.gitignore` | 默认忽略目录内的所有文件，避免误提交到 Git |

会话数据只保存在工作目录中的 `.tt/`。只有带轮次编号的会话和空白会话会出现在列表中。请将会话文件和轮次日志一起保留。

会话和图片未加密。复制、打包或同步项目时，请留意是否包含 `.tt/`。内置的目录列表和搜索默认跳过此目录，明确指定文件路径和 Shell 命令仍可访问它。

### 完整历史回放

TUI 只在内存中保留最近约 192 KiB、最多 300 条显示记录，工具默认显示摘要。每次发送都会从第一条消息开始构建完整的 Responses `input`，包括历史图片、助手消息、完整工具参数与返回值，以及服务返回的 `reasoning` 项和 `encrypted_content`。退出重启不改变回放顺序，历史工具调用不会重新执行。

- 会话文件中的 `turn` 对应轮次日志文件名。每行直接保存一个 item，依次写入用户输入、成功响应中 `response.output` 的各项和工具返回的 `function_call_output`。用户粘贴和 `image_view` 返回的图片都在 `input_image` 的 `image_url` 字段中直接保存完整的 Base64 Data URL。
- 终端实时显示流式文本。轮次日志不保存请求参数、响应外层字段、流式片段或错误事件。
- 回放按 `call_id` 匹配工具调用和结果。若程序中断，未写完的末行会被忽略，缺少结果的调用会被标注为执行状态未知。
- 请求设置 `store: false` 并请求返回加密推理数据，实际可用字段取决于模型和网关。
- 不自动裁剪历史。超过 256 KiB 的输入缓存会临时写入磁盘。长对话的传输量、Token 消耗和费用可能持续增长。若超出模型或网关限制，请用 `/new` 开始新会话。
- 轮次日志可能包含文件内容、命令输出和网页数据。请妥善保护整个 `.tt/`。更换 API 服务后，继续发送会将该会话的完整历史传给新服务。

## 工具和边界

**默认完全访问**。所有工具直接执行，包括写文件、运行 Shell 命令和发起网络请求。请只在信任的项目和模型服务上使用。输入 `/approval on` 后，`write`、`edit`、`shell` 和 `web_fetch` 会在执行前逐次请求确认。设置按工作目录保存在本地，从下一轮任务开始生效，切换对话和重启程序后仍然有效。

- `list`、`read`、`glob`、`grep` 在工作目录内自动执行，结果会发给当前模型。不要在含有不应上传的密钥或私密文件的目录运行。搜索跳过 .tt、.git、target、node_modules，未解析 .gitignore。
- `image_view` 通过相对路径 `path` 查看工作目录内的图片，例如 `{"path":"screenshots/home.png"}`。每次读取一张 PNG、JPEG、WebP 或静态 GIF，最大 16 MiB。即使开启确认也会自动发送给模型，Base64 Data URL 直接写入 `function_call_output`。模型和网关需支持 Responses 工具结果中的 `input_image`。
- `write`、`edit` 写入文件，edit 要求待替换文本唯一。内置文件工具拒绝绝对路径、上级目录和符号链接。文本文件上限 2 MiB。
- `shell` 函数接收字符串参数 `command`。tt 按顺序执行各次调用，开启确认时逐次审批。每次调用都从工作目录启动新的 `/bin/sh`，可直接使用相对路径，`cd` 只对当前命令生效。**没有操作系统沙箱**，命令拥有当前用户的文件与网络权限，可以访问目录之外的资源。
- 每次 Shell 调用最长执行 60 秒，审批等待时间不计入。tt 通过 `function_call_output` 返回退出状态、标准输出和标准错误，超时会保留已捕获的输出。
- `web_fetch` 向指定 URL 发起 HTTP(S) GET，最长 20 秒，不跟随重定向。注意检查内网地址。
- 单轮任务不限制模型请求和工具调用次数。如果模型持续调用工具，费用可能不断增加。按 Esc 或 Ctrl+C 可停止本轮任务，已执行的操作不会回滚。
- 读取、搜索、Shell 及网页结果按约 16 KiB 截断。

## 本地验证

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

测试使用临时工作目录和回环 HTTP 服务，无需真实密钥。macOS 剪贴板测试使用独立的测试粘贴板。

## 持续集成与发布

[GitHub Actions](../../actions/workflows/ci-cd.yml) 在 Linux x86_64 和 macOS Apple Silicon 上检查格式、运行 Clippy 和测试。提交 PR 会触发检查，推送到 `master` 或手动运行还会构建 Release 二进制包，可从运行详情页的 Artifacts 下载。

发布正式版时，先确认 `Cargo.toml` 和 `Cargo.lock` 中的版本已更新并提交。在通过检查的提交上打标签并推送，例如以下命令适用于 0.1.0 版。

```sh
git tag v0.1.0
git push origin v0.1.0
```

标签必须是与包版本一致的 `v主版本.次版本.修订号`。两个平台全部通过后，工作流会创建 GitHub Release，附上两个压缩包和 SHA256SUMS。下载到同一目录后可用 `shasum -a 256 -c SHA256SUMS` 校验两个包。
