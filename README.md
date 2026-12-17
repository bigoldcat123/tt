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

只向配置的服务发送 Responses 请求。可以传入 API 根地址或完整的 `/responses` 地址。如果填入了 `/chat/completions`，程序会将结尾替换为 `/responses`。网关需要支持 Responses 工具调用。请选择可信的服务和 HTTPS 地址。

## 操作

| 快捷键或命令 | 功能 |
| --- | --- |
| Enter、Ctrl+J | 发送、换行。支持粘贴多行文本 |
| ←、→、Home、End、Ctrl+U | 编辑、跳转到开头或末尾、清空输入 |
| Ctrl+N 或 `/new` | 新建对话 |
| Ctrl+L 或 `/sessions` | 打开对话列表，按 ↑↓ 选择、Enter 打开 |
| `/todo`、`/help` | 查看当前待办、快捷键 |
| 鼠标滚轮 | 上下滚动对话历史或审批内容，每次 3 行 |
| PgUp、PgDn | 按页滚动历史消息或审批内容 |
| y、n | 允许或拒绝当前操作 |
| Esc | 停止本轮任务、关闭面板或回到底部 |
| Ctrl+C、`/quit` | 空闲时退出，任务运行时 Ctrl+C 取消任务 |

## 工作目录和数据

默认工作目录为启动目录。相同目录下的所有对话共享磁盘文件，每个对话有独立的历史和待办。启动时打开最近修改的对话。若它已被别的终端锁定，自动新建对话。

默认记录位置为 `~/.local/state/tt/`。设置了 `XDG_STATE_HOME` 时使用其下的 `tt/`，也可直接用 `TT_HOME` 指定记录根目录。建议把它放在项目之外。每个工作目录按规范化路径分组，每个对话对应一个明文 JSONL 文件，包含聊天记录、工具摘要和待办。命令和输出可能涉及隐私。

程序在内存中保留最近约 192 KiB、最多 300 条记录。下一轮会携带最近最多 64 KiB 的用户和助手文本及当前待办。原始工具结果在当前轮次内回传。请求设置 `store: false`，第三方网关的数据处理规则由服务方决定。

## 工具和边界

- `list`、`read`、`glob`、`grep` 在工作目录内自动执行，结果会发给当前模型。不要在含有不应上传的密钥或私密文件的目录运行。搜索跳过 .git、target、node_modules，未解析 .gitignore。
- `write`、`edit` 经确认后写入文件，edit 要求待替换文本唯一。内置文件工具拒绝绝对路径、上级目录和符号链接。文本文件上限 2 MiB。
- `shell` 经确认后运行 /bin/sh，工作目录为起点，超时 60 秒。**没有操作系统沙箱**，命令拥有当前用户的文件与网络权限，可以访问目录之外的资源。确认前请检查完整命令。
- `web_fetch` 经确认后向指定 URL 发起 HTTP(S) GET，最长 20 秒，不跟随重定向。注意检查内网地址。
- `todo` 更新当前对话的 Markdown 清单。
- 一轮任务最多请求模型 16 次、调用工具 32 次。读取、搜索、Shell 及网页结果按约 16 KiB 截断。取消任务不会回滚已执行的操作。

## 本地验证

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
```

测试使用临时工作目录和回环 HTTP 服务，无需真实密钥。
