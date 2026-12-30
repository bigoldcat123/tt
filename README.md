# tt

tt 是一款轻量的终端 AI 编程助手。你可以用自然语言让它读懂项目、修改代码、运行测试，也可以直接粘贴报错截图，继续排查问题。

## 安装

支持 macOS（Apple Silicon）和 Linux（x86_64、ARM64）。Linux ARM64 安装包从 v0.1.1 起提供。

在 Bash 或 Zsh 中运行以下命令即可安装或升级到[最新版本](https://github.com/bigoldcat123/tt/releases/latest)。

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/bigoldcat123/tt/master/install.sh)
```

如果找不到 `tt` 命令，运行 `export PATH="$HOME/.local/bin:$PATH"`。

## 快速开始

进入项目目录，输入 OpenAI API 密钥（输入时不显示），在当前目录启动 tt。

```bash
printf 'API Key > '
read -rs OPENAI_API_KEY
echo
OPENAI_API_KEY="$OPENAI_API_KEY" tt
unset OPENAI_API_KEY
```

`tt` 和 `tt chat` 都会启动交互模式。用 `tt -C ./project` 指定工作目录。

交互窗口底部显示当前会话累计的输入和输出 Token 总数，以及缓存命中率，例如 `2.4K tok/98.1%`。每次模型返回用量后更新，续聊时恢复。缓存命中率按提供缓存明细的请求计算，用累计命中量除以累计输入量，暂无数据时显示 `—`。

默认使用 `gpt-5-mini`。可通过 `OPENAI_MODEL` 切换模型，或通过 `OPENAI_BASE_URL` 指定兼容 Responses API 的服务地址。

**默认允许直接修改文件、运行命令和发起网络请求。** 如需逐次确认，请在发送第一个任务前输入 `/approval on`。

可以先试试这个任务：

> 找到项目入口，解释程序的启动流程，并告诉我怎么运行测试。

## 一次性执行

设置好 `OPENAI_API_KEY` 后，用 `tt exec` 执行一轮任务。省略提示词时从标准输入读取。

```bash
tt exec "解释这个项目的启动流程"
tt exec --effort high "分析项目中的并发问题"
tt -C ./project exec "分析项目的模块依赖" > result.md
printf '列出项目里的测试文件' | tt exec
```

`--effort` 设置本次任务的思考强度，可选 `low`、`medium`（默认）或 `high`。

每次运行 `exec` 都会新建独立会话，不加载已有对话，并把本轮消息、工具调用和结果保存在 `.tt/`。标准输出只包含最终回复。任务失败时，错误写入标准错误，退出码非零。

**工具权限与交互模式相同。** 默认可直接修改文件、执行命令和请求网页。工作目录开启 `/approval on` 后，`exec` 自动拒绝需要确认的操作，模型仍可继续完成任务。

## 常用操作

| 操作 | 快捷键或命令 |
| --- | --- |
| 粘贴截图 | `Ctrl+V` |
| 新建对话 | `Ctrl+N` |
| 恢复历史对话 | `Ctrl+L` |
| 停止当前任务 | `Esc` |
| 查看帮助 | `/help` |

## 开源协议

[MIT](LICENSE) © 2026 bigoldcat123
