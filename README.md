# tt

用 Rust 写的轻量终端 Agent，面向 macOS 和 Linux。模型通过远程 Responses API 运行。界面用 crossterm，网络使用 libcurl，会话按工作目录保存在本地。空闲时阻塞等待终端输入，只有执行任务时才启动工作线程。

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

只向配置的服务发送 Responses 请求。可以传入 API 根地址或完整的 `/responses` 地址。如果填入了 `/chat/completions`，程序会将结尾替换为 `/responses`。模型和网关需要同时支持函数调用、[原生 Shell 的本地模式](https://developers.openai.com/api/docs/guides/tools-shell#local-shell-mode)和[本地 Skills](https://developers.openai.com/api/docs/guides/tools-skills#use-skills-with-local-shell-mode)。tt 不会自动切回旧的自定义 Shell 函数。请选择可信的服务和 HTTPS 地址。

## 操作

| 快捷键或命令 | 功能 |
| --- | --- |
| Shift+Tab | 在输入框中循环切换推理强度，底栏显示当前档位 |
| 鼠标左键拖选 | 高亮可见文本，松开后自动复制到系统剪贴板，底栏提示复制结果 |
| Ctrl+V | 粘贴剪贴板中的截图、单张或多张图片 |
| Backspace、Delete | 删除光标前、后的文字或整张图片 |
| Enter、Ctrl+J | 发送、换行。支持粘贴多行文本 |
| ←、→、Home、End、Ctrl+U | 编辑、跳转到开头或末尾、清空输入 |
| Ctrl+N 或 `/new` | 新建对话 |
| Ctrl+L 或 `/sessions` | 打开对话列表，按 ↑↓ 选择、Enter 打开 |
| `/skills [关键词]` | 列出当前工作目录的 skill，按名称、简介或路径筛选 |
| `/todo`、`/help` | 查看当前待办、快捷键 |
| 鼠标滚轮 | 上下滚动对话历史或审批内容，每次 3 行 |
| PgUp、PgDn | 按页滚动历史消息或审批内容 |
| `/approval` | 查看当前工作目录的工具权限 |
| `/approval on`、`/approval off` | 开启确认、恢复完全访问 |
| y、n | 开启确认后，允许或拒绝当前操作 |
| Esc | 停止本轮任务、关闭面板或回到底部 |
| Ctrl+C、`/quit` | 空闲时退出，任务运行时 Ctrl+C 取消任务 |

启动时推理强度默认为 `medium`（中等）。空闲时按 Shift+Tab 按 `low`（低）→ `medium`（中等）→ `high`（高）→ `low` 循环切换。切换对话时保留当前档位，重启后恢复默认值。每轮任务的所有请求都通过 `reasoning.effort` 发送该档位，请使用支持相应档位的模型和网关。

拖选可跨行或反向进行。复制时保留原文换行和缩进，自动拼接终端折行的内容。单击或仅选中空白不会覆盖剪贴板。macOS 使用系统自带的 `pbcopy`，Linux 的 Wayland 需安装 wl-clipboard，X11 需安装 xclip。远程运行时使用运行 tt 的机器上的剪贴板。

## 工作目录中的 skill

tt 依次在选定工作目录的 `./tt/skills/` 和 `./.agents/` 下递归查找 `SKILL.md`，包括 `.agents/skills/` 下的文件。缺失的目录和符号链接会跳过。tt 不会向上查找，也不会扫描用户目录或全局位置。

例如，在项目里创建 `tt/skills/review/SKILL.md`，写入以下内容。

```markdown
---
name: review
description: 审查 Rust 代码改动
---
先检查修改涉及的边界条件，再列出缺少的测试。
```

输入 `/skills` 查看列表，或用 `/skills rust` 筛选。命令只在本地运行，每次都会重新扫描。文件头可省略，缺少 `name` 时使用所在目录名。

每轮开始时，tt 会刷新列表，通过原生 Shell 工具的 `environment.skills` 发送最多 200 个本地 skill。每项包含名称、简介和工作目录内的相对目录路径，例如 `tt/skills/review`。可以直接说「用 review 检查这次改动」。tt 不会预先上传 skill 文件包。模型按需读取的文件内容会作为工具结果发给服务并进入对话历史。

## 粘贴图片

复制一张截图，或在 Finder / 文件管理器中选中多张图片后复制。回到 tt 按 **Ctrl+V**，看到 `[Image #1][Image #2]` 后输入问题并按 Enter。可以多次粘贴，使用方向键在图片之间插入文字，也可以只发送图片。按 Ctrl+U 清空草稿。

- macOS 通过系统自带的 osascript 和 AppKit 读取剪贴板。Linux 的 Wayland 需安装 wl-clipboard，X11 需安装 xclip。远程运行时，Ctrl+V 读取运行 tt 的机器上的剪贴板。
- 终端自己的粘贴快捷键（如 ⌘V）是否传递图片取决于终端。若终端发送的是文本，tt 会识别整段由本机图片路径或 file:// 地址组成的粘贴内容，支持换行、引号和转义空格。拖入文件时也需要终端把路径作为粘贴事件发送。其他文本按普通粘贴处理。
- 支持 PNG、JPEG、WebP 和静态 GIF。每条新消息最多粘贴 16 张，原始文件合计最多 16 MiB。历史图片不占本次粘贴额度。模型和网关需要支持 Responses 图片输入。
- 粘贴产生临时快照，发送时在工作目录的 `.tt/attachments/` 下按 SHA-256 去重。图片以原始文件形式保留，JSONL 只记录有序的文本和附件相对路径。删除未发送的图片或正常退出会清理相应临时文件。
- 按 Enter 后以 `input_image` 和 Base64 Data URL 发送给当前服务。每次请求都会重新加载并发送此对话的全部历史图片。模型也可通过 `read_image` 按图片在整个对话中出现的顺序重读图片。请留意截图中可能包含的隐私信息。

## 工作目录和数据

默认工作目录为启动目录。相同目录下的所有对话共享磁盘文件，每个对话有独立的历史和待办。启动时打开最近修改的对话。若它已被别的终端锁定，自动新建对话。

启动时，tt 会在选定的工作目录下创建隐藏目录 `.tt/`。工作目录需要可写。移动项目时一起移动这个目录，就能继续使用原来的会话。

| 相对路径 | 用途 |
| --- | --- |
| `.tt/<时间戳>.jsonl` | 每个对话一个文件，包含消息、工具摘要、待办和图片引用 |
| `.tt/events/<会话编号>/<轮次编号>.jsonl` | 每轮的用户输入、请求参数、完整响应、错误事件和工具结果 |
| `.tt/attachments/` | 发送过的图片，首次发送时创建 |
| `.tt/require-approval` | 开启工具确认时存在 |
| `.tt/.gitignore` | 默认忽略目录内的所有文件，避免误提交到 Git |

会话数据只保存在工作目录中的 `.tt/`。只有带轮次编号的会话和空白会话会出现在列表中。请将会话、事件和附件一起保留。

会话和图片未加密。复制、打包或同步项目时，请留意是否包含 `.tt/`。内置的目录列表和搜索默认跳过此目录，明确指定文件路径和 Shell 命令仍可访问它。

### 完整历史回放

TUI 只在内存中保留最近约 192 KiB、最多 300 条显示记录，工具默认显示摘要。每次发送都会从第一条消息开始构建完整的 Responses `input`，包括历史图片、助手消息、完整工具参数与返回值，以及服务返回的 `reasoning` 项和 `encrypted_content`。退出重启不改变回放顺序，历史工具调用不会重新执行。

- 会话文件中的 `turn` 对应事件文件名。每个输入或输出项只需记录一次。请求记录保存参数和 `input_count`，表示该次请求包含的历史项数。图片在本地以附件路径引用，发送时还原成原始图片数据。文件缺失或校验失败时会报错。
- 终端实时显示流式文本。事件文件只保存完整响应 `response.completed` 和异常事件 `response.failed`、`response.incomplete`、`error`，跳过 `delta` 等中间事件。
- 回放使用 `response.completed` 中的完整 `output`，再依次追加匹配的 `function_call_output`。旧日志中的流式片段会自动跳过，无需迁移。如果执行中断导致某个调用没有结果，回放时会明确标注执行状态未知。
- 请求设置 `store: false` 并请求返回加密推理数据，实际可用字段取决于模型和网关。
- 不自动裁剪历史。超过 256 KiB 的输入缓存会临时写入磁盘。长对话的传输量、Token 消耗和费用可能持续增长。若超出模型或网关限制，请用 `/new` 开始新会话。
- 事件文件可能包含文件内容、命令输出和网页数据。请妥善保护整个 `.tt/`。更换 API 服务后，继续发送会将该会话的完整历史传给新服务。

## 工具和边界

**默认完全访问**。所有工具直接执行，包括写文件、运行 Shell 命令和发起网络请求。请只在信任的项目和模型服务上使用。输入 `/approval on` 后，`write`、`edit`、`shell` 和 `web_fetch` 会在执行前逐次请求确认。设置按工作目录保存在本地，从下一轮任务开始生效，切换对话和重启程序后仍然有效。

- `list`、`read`、`glob`、`grep` 在工作目录内自动执行，结果会发给当前模型。不要在含有不应上传的密钥或私密文件的目录运行。搜索跳过 .tt、.git、target、node_modules，未解析 .gitignore。
- `write`、`edit` 写入文件，edit 要求待替换文本唯一。内置文件工具拒绝绝对路径、上级目录和符号链接。文本文件上限 2 MiB。
- 原生 `shell_call` 由 tt 在本机按顺序执行。开启确认时每条命令单独审批。每条命令都从工作目录启动新的 `/bin/sh`，可直接使用相对路径，`cd` 只对当前命令生效。**没有操作系统沙箱**，命令拥有当前用户的文件与网络权限，可以访问目录之外的资源。
- 同一组命令共享 `timeout_ms` 指定的执行时间，最长 60 秒，审批等待时间不计入。tt 按原顺序用 `shell_call_output` 返回每条命令的标准输出、标准错误和退出码或超时状态。超时保留已捕获的输出。服务指定 `max_output_length` 时，整组命令共享该字符额度。
- `web_fetch` 向指定 URL 发起 HTTP(S) GET，最长 20 秒，不跟随重定向。注意检查内网地址。
- `todo` 更新当前对话的 Markdown 清单。
- 单轮任务不限制模型请求和工具调用次数。如果模型持续调用工具，费用可能不断增加。按 Esc 或 Ctrl+C 可停止本轮任务，已执行的操作不会回滚。
- 读取、搜索、Shell 及网页结果按约 16 KiB 截断。

## 本地验证

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

测试使用临时工作目录和回环 HTTP 服务，无需真实密钥。macOS 剪贴板测试使用独立的测试粘贴板。
