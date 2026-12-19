<div align="center">

# cursor-byok

在 Cursor 中使用你自己的模型 API。

[下载](https://github.com/leehainuo/cursor-byok/releases) · [提交问题](https://github.com/leehainuo/cursor-byok/issues) · [English](./README.md)

[![Release](https://img.shields.io/github/v/release/leehainuo/cursor-byok?style=flat-square)](https://github.com/leehainuo/cursor-byok/releases)
[![License](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](./LICENSE)
![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)

</div>

![将 cursor-byok 连接到多种模型 API](./images/en-brand-1.png)

![cursor-byok 控制面板](./images/en-home-1.png)

## 项目简介

cursor-byok 是一个开源的本地 Cursor 模型网关与原生 NSH 桌面应用。接入你自己的模型渠道与 API Key，完整保留 Cursor 客户端原生 Agent 循环、工具调用、Skills、MCP、子代理与官方账号并存能力。

架构与实现详见[桌面端说明](./apps/desktop/README.md)、[内嵌网关库说明](./server/README.md)、[系统设计](./DESIGN.md)、[工程验收矩阵](./support/verification.md)及[上游对比](./support/upstream-comparison.md)。

## 主要功能

- **Cursor 原生 Agent 接管**：在「系统设置 → Cursor 接入」初始化并信任本地根证书后，一键开启底栏「Cursor 接管」开关，通过本机 `127.0.0.1` 受管 HTTPS 代理接管自定义模型请求，关闭开关时自动还原 Cursor 设置。
- **四种内置协议**：原生支持 **OpenAI Chat Completions**（`/v1/chat/completions`）、**OpenAI Responses**（`/v1/responses`）、**Anthropic Messages**（`/v1/messages`）与 **Google Gemini**（`generateContent` / `streamGenerateContent`，支持外部 API、模型测试与 Git 提交信息生成）。
- **渠道与多授权管理**：支持拉取服务商模型目录、单渠道最多 32 份授权轮换（密钥保存在系统凭据存储：macOS 钥匙串、Windows 凭据管理器、Linux Secret Service）、上下文与输出上限配置、自定义单价，以及文本响应、工具调用、图片输入三类受控连接测试。
- **持久化外部 API（`/byok/v1/*`）**：在 `127.0.0.1:<端口>` 暴露 `GET /byok/v1/models` 与 `POST /byok/v1/{chat/completions,responses,messages}` 供其他本机程序调用；端口与自动启动状态持久化保存，独立访问密钥存入系统凭据存储，运行周期独立于 Cursor 接管开关。
- **原生 Git 提交与可观测性**：支持为 Cursor 原生 Git 提交信息生成按钮单独绑定模型与提示词；提供 Token 用量、缓存命中率、365 天活跃热力图、单次调用发送尝试时间线及脱敏 JSON 导出。

![cursor-byok 模型设置](./images/en-model-1.png)

## 工作原理

```text
Cursor 客户端（原生客户端 Agent 循环、工具调用、MCP、Skills）
    │
    │ 127.0.0.1 HTTPS 代理（受信任的本地 CA）
    │ AvailableModels + BidiAppend / RunInferenceSSE + WriteGitCommitMessage
    ▼
cursor-byok NSH 桌面端与内嵌 cursor-server
    │                                   ▲
    │                                   │ 127.0.0.1:<端口>/byok/v1/*
    │                                   └── 其他本机工具 / CLI（独立 Bearer 密钥）
    ▼
你配置的模型服务商（OpenAI Chat · OpenAI Responses · Anthropic · Gemini）
```

cursor-byok 通过本地代理解析 Cursor 请求并下发客户端循环开关，使 Cursor 在本地驱动原生 Agent 工具循环，仅在单轮模型推理时通过 `BidiAppend` + `RunInferenceSSE` 调用本地网关。官方模型请求原样直通 Cursor 官方服务；API Key 保存在操作系统凭据存储中，调用与尝试元数据保存在本地 SQLite 数据库。

## 项目初衷

许多 Agent 产品将工具能力与固定的模型、订阅和计费方案绑定，用户只能使用平台提供的模型通道。

cursor-byok 将模型选择权交还给用户。开发者可以充分利用已有的 API 和额度，自由选择适合自己的模型与服务商，并在本机清晰核对每一次出站发送尝试与费用估算。

## 致谢

本项目基于 [leookun/cursor-byok](https://github.com/leookun/cursor-byok)，由 [leehainuo](https://github.com/leehainuo) 独立维护。感谢原作者及所有贡献者。

项目采用 [MIT License](./LICENSE)。原作者版权声明和完整许可文本见[第三方许可](./THIRD-PARTY-LICENSES.md)。
