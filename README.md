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

`tt exec [提示词]` 预留给一次性无头执行，计划只输出最终结果。当前为空实现，直接退出，不调用模型。

默认使用 `gpt-5-mini`。可通过 `OPENAI_MODEL` 切换模型，或通过 `OPENAI_BASE_URL` 指定兼容 Responses API 的服务地址。

**默认允许直接修改文件、运行命令和发起网络请求。** 如需逐次确认，请在发送第一个任务前输入 `/approval on`。

可以先试试这个任务：

> 找到项目入口，解释程序的启动流程，并告诉我怎么运行测试。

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
