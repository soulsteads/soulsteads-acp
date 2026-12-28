# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

Esta é a tradução em português (Brasil) do [README em inglês](README.md), que é a versão de referência.

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**Integre agentes de programação existentes ao seu aplicativo Rust.**

Soulsteads ACP é uma biblioteca cliente Rust para o Agent Client Protocol (ACP). Crie um editor, ferramenta de terminal ou fluxo de trabalho usando um agente de programação compatível já instalado, em vez de escrever seu próprio cliente de protocolo. Inicie sessões, envie prompts e transmita o progresso ao seu aplicativo. Use seu próprio agente ou adaptador compatível com ACP e sua própria autenticação junto ao modelo; não é necessário outro serviço Soulsteads, runtime de modelo ou plataforma de chat.

[Adicione o SDK publicado](#add-acp-to-your-app) · [Conecte a partir de Rust](#use-it-from-rust) · [Agentes compatíveis](docs/HARNESSES.md) · [Exemplo opcional para desenvolvedores](#try-it)

<a name="add-acp-to-your-app"></a>
## Adicione ACP ao seu aplicativo

[Adicione o SDK publicado ao seu projeto Cargo](docs/CLIENT-GUIDE.md#install-the-sdk) e configure o agente compatível com ACP que seu aplicativo realmente usará. Não é necessário executar primeiro um exemplo de terminal nem outro serviço. Para a CLI de rede separada, [instale uma versão nativa do ACP](docs/RELEASES.md) e [configure seu cliente e listener](docs/NETWORK.md).

**Compatibilidade com Linux:** as verificações básicas dos pacotes nativos v0.2.1 passaram no Ubuntu x86-64 e ARM64. O instalador da suíte v0.2.0 foi testado no Arch x86-64; os executáveis Linux v0.2.1 também exibiram suas versões no Arch. Espera-se que o Omarchy funcione com os mesmos requisitos (glibc 2.39+, Bash, curl, tar, coreutils e certificados CA), mas ele não foi testado separadamente. O comando da suíte instala apenas a CLI opcional do ACP na versão estável fixada; não inicia serviços nem publica um crate.

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## O que você pode criar

**Uma ação “Explicar este projeto” em um editor.** Inicie um agente de programação instalado no projeto aberto e mostre o andamento ao lado dos arquivos que o usuário está lendo. O editor não precisa implementar um seletor de modelos nem gerenciar a autenticação do agente.

**Uma etapa de preparação de release que redige, mas não publica.** Envie uma solicitação pontual para resumir uma alteração, reúna o texto e apresente o rascunho para revisão humana. Seu fluxo de trabalho decide o que fazer com o resultado e se concede alguma permissão solicitada.

**Uma ferramenta que funciona com mais de um agente.** Comece com o agente preferido da equipe e permita que outra pessoa configure o mesmo aplicativo para usar um executável compatível diferente. A interface do aplicativo permanece a mesma; os recursos de cada agente podem variar.

<a name="use-it-from-rust"></a>
## Use a partir de Rust

- [Abrir uma sessão, enviar um prompt e coletar atualizações](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Usar um agente em um fluxo de trabalho pontual](docs/WORKFLOW-HOSTS.md)
- [Compartilhar um agente configurado por uma conexão de rede autenticada](docs/NETWORK.md), um recurso opcional
- [Executar uma instalação do OpenCode](docs/NETWORK.md#opencode-native-api) por meio do adaptador nativo opcional

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## Exemplo opcional para desenvolvedores

A partir de uma cópia local do repositório, peça a um agente instalado que explique seu espaço de trabalho atual:

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Substitua o caminho do executável e os argumentos opcionais pelo comando de inicialização ACP compatível com seu agente. O exemplo usa seu login existente no shell e recusa solicitações de permissão. Consulte [o guia do exemplo de terminal](docs/CLIENT-GUIDE.md#try-it) e [os comandos de inicialização dos agentes](docs/HARNESSES.md).

<a name="what-it-owns"></a>
As solicitações de permissão são negadas por padrão. O crate é um cliente de protocolo, não um sandbox; execute apenas executáveis confiáveis. [Leia sobre o escopo da biblioteca e os comandos de teste](docs/CLIENT-GUIDE.md#what-it-owns).

*Parte da [infraestrutura de agentes em equipe da Soulsteads](https://github.com/soulsteads/soulsteads); pode ser usado em um aplicativo independente.*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
