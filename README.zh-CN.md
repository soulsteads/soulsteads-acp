# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

本文是 [英文 README](README.md) 的简体中文译本。以英文版本为准。

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**将现有编程智能体集成到你的 Rust 应用。**

Soulsteads ACP 是 Agent Client Protocol（ACP）的 Rust 客户端库。无需自行编写协议客户端，即可围绕已安装且受支持的编程智能体构建编辑器、终端工具或工作流。启动会话、发送提示并将进度流式传递给应用。使用你自己的 ACP 兼容智能体或适配器以及模型登录；无需额外的 Soulsteads 服务、模型运行时或聊天平台。

[添加已发布的 SDK](#add-acp-to-your-app) · [从 Rust 连接](#use-it-from-rust) · [受支持的智能体](docs/HARNESSES.md) · [可选开发者示例](#try-it)

<a name="add-acp-to-your-app"></a>
## 将 ACP 添加到应用

[将已发布的 SDK 添加到 Cargo 项目](docs/CLIENT-GUIDE.md#install-the-sdk)，再配置应用实际要使用的 ACP 兼容智能体。无需先运行终端示例或其他服务。如需独立的网络 CLI，请[安装 ACP 原生发行包](docs/RELEASES.md)并[配置客户端与监听器](docs/NETWORK.md)。

**Linux 兼容性：** Ubuntu x86-64 和 ARM64 已通过 v0.2.1 原生软件包的基本功能测试。Arch x86-64 已通过 v0.2.0 套件安装器的测试；v0.2.1 Linux 可执行文件也能在 Arch 上正确显示版本。Omarchy 在满足相同前提条件时预计可用（glibc 2.39+、Bash、curl、tar、coreutils 和 CA 证书），但尚未单独测试。套件命令仅安装固定稳定版本的可选 ACP CLI，不会启动服务或发布 crate。

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## 你可以构建什么

**编辑器中的“解释此项目”操作。** 在打开的项目中启动已安装的编程智能体，在用户正在阅读的文件旁展示进度。编辑器无须开发自己的模型选择器，也无须管理智能体的登录。

**只起草、不发布的发布准备步骤。** 发送一次性请求来概述某个变更，收集文本，并请人工审阅草稿。工作流决定如何处理结果，以及是否批准任何权限请求。

**能够使用多个智能体的工具。** 从团队偏好的智能体开始，再让其他人将同一应用指向不同的兼容可执行文件。应用界面保持不变，但各智能体的能力仍可能不同。

<a name="use-it-from-rust"></a>
## 从 Rust 中使用

- [创建会话、发送提示并收集更新](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [在一次性工作流中使用智能体](docs/WORKFLOW-HOSTS.md)
- [通过经过身份验证的网络连接共享已配置的智能体](docs/NETWORK.md)（可选功能）
- 通过可选的原生适配器[运行已安装的 OpenCode 可执行文件](docs/NETWORK.md#opencode-native-api)

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## 可选开发者示例

在本地检出的仓库中，请已安装的智能体解释当前工作区：

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

将可执行文件路径及可选参数替换为智能体支持的 ACP 启动命令。该示例会使用现有 shell 登录并拒绝权限请求。参阅[终端示例指南](docs/CLIENT-GUIDE.md#try-it)与[智能体启动命令](docs/HARNESSES.md)。

<a name="what-it-owns"></a>
默认情况下拒绝权限请求。这个 crate 是协议客户端，而不是沙箱；只启动受信任的可执行文件。[了解库的职责范围和测试命令](docs/CLIENT-GUIDE.md#what-it-owns)。

*属于 [Soulsteads 团队智能体基础设施](https://github.com/soulsteads/soulsteads)，可在独立应用中使用。*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
