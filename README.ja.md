# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

この文書は [英語版 README](README.md) の日本語訳です。英語版が正本です。

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**既存のコーディングエージェントを Rust アプリに組み込む。**

Soulsteads ACP は Agent Client Protocol (ACP) 向けの Rust クライアントライブラリです。独自のプロトコルクライアントを実装する代わりに、対応するインストール済みコーディングエージェントを使ってエディター、端末ツール、ワークフローを構築できます。セッションを開始し、プロンプトを送り、進行状況をアプリへストリーミングします。ACP 対応のエージェントまたはアダプターと、ご自身のモデル認証を使用してください。追加の Soulsteads サービス、モデルランタイム、チャットプラットフォームは不要です。

[公開済み SDK を追加](#add-acp-to-your-app) · [Rust から接続](#use-it-from-rust) · [対応エージェント](docs/HARNESSES.md) · [任意の開発者向けサンプル](#try-it)

<a name="add-acp-to-your-app"></a>
## アプリに ACP を追加

[公開済み SDK を Cargo プロジェクトに追加](docs/CLIENT-GUIDE.md#install-the-sdk)し、アプリが実際に使う ACP 対応エージェントを設定します。端末サンプルや別のサービスを先に動かす必要はありません。独立したネットワーク CLI を使う場合は、[ACP のネイティブリリースをインストール](docs/RELEASES.md)し、[クライアントとリスナーを設定](docs/NETWORK.md)してください。

**Linux の互換性:** Ubuntu x86-64 と ARM64 で v0.2.1 のネイティブパッケージの動作確認に合格しています。Arch x86-64 では v0.2.0 のスイートインストーラーを確認し、v0.2.1 の Linux 実行ファイルもバージョンを表示できました。Omarchy も同じ前提条件（glibc 2.39 以上、Bash、curl、tar、coreutils、CA 証明書）を満たせば動作する見込みですが、個別の検証は行っていません。スイートのコマンドは固定された安定版の 任意の ACP CLI のみをインストールし、サービスの起動や crate の公開は行いません。

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## 作れるもの

**エディターの「このプロジェクトを説明する」アクション。** 開いているプロジェクト内でインストール済みのコーディングエージェントを起動し、ユーザーが読んでいるファイルの横に進捗を表示します。エディター独自のモデル選択機能やエージェントのサインイン管理は不要です。

**下書きは作るが公開はしないリリース準備ステップ。** 変更の要約を求める一度限りのリクエストを送り、テキストを集めて人の確認に回します。結果をどう処理するか、権限リクエストを許可するかはワークフローが決めます。

**複数のエージェントに対応するツール。** まずチームが使い慣れたエージェントを利用し、その後、同じアプリで別の互換実行ファイルを指定できるようにします。アプリのインターフェースは維持されますが、エージェントごとの機能は異なる場合があります。

<a name="use-it-from-rust"></a>
## Rust から使う

- [セッションを開き、プロンプトを送信し、更新を収集する](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [一度限りのワークフローでエージェントを使う](docs/WORKFLOW-HOSTS.md)
- [認証されたネットワーク接続を介して設定済みエージェントを共有する](docs/NETWORK.md)（オプション機能）
- オプションのネイティブアダプターで[インストール済みの OpenCode 実行ファイルを起動する](docs/NETWORK.md#opencode-native-api)

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## 任意の開発者向けサンプル

リポジトリのチェックアウトから、インストール済みエージェントに現在のワークスペースの説明を依頼します：

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

実行ファイルのパスと任意の引数はエージェントが対応する ACP 起動コマンドに置き換えてください。この例は既存のシェルログインを使い、権限要求を拒否します。[端末サンプルのガイド](docs/CLIENT-GUIDE.md#try-it)と[エージェントの起動コマンド](docs/HARNESSES.md)を参照してください。

<a name="what-it-owns"></a>
権限リクエストはデフォルトで拒否されます。このクレートはプロトコルクライアントであり、サンドボックスではありません。信頼できる実行ファイルだけを起動してください。[ライブラリの責務とテストコマンドを確認する](docs/CLIENT-GUIDE.md#what-it-owns)。

*[Soulsteads のチームエージェント基盤](https://github.com/soulsteads/soulsteads)の一部です。独立したアプリにも利用できます。*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
