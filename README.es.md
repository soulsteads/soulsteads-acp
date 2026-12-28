# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

Esta es la traducción al español del [README en inglés](README.md), que es la versión de referencia.

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**Integra agentes de programación existentes en tu aplicación Rust.**

Soulsteads ACP es una biblioteca cliente de Rust para Agent Client Protocol (ACP). Crea un editor, una herramienta de terminal o un flujo de trabajo alrededor de un agente de programación compatible ya instalado, en vez de escribir tu propio cliente de protocolo. Inicia sesiones, envía instrucciones y transmite el progreso a tu aplicación. Usa tu propio agente o adaptador compatible con ACP y tu propia sesión del modelo; no necesitas otro servicio de Soulsteads, un entorno de ejecución de modelos ni una plataforma de chat.

[Añade el SDK publicado](#add-acp-to-your-app) · [Conecta desde Rust](#use-it-from-rust) · [Agentes compatibles](docs/HARNESSES.md) · [Ejemplo opcional para desarrolladores](#try-it)

<a name="add-acp-to-your-app"></a>
## Añade ACP a tu aplicación

[Añade el SDK publicado a tu proyecto Cargo](docs/CLIENT-GUIDE.md#install-the-sdk) y configura el agente compatible con ACP que utilizará realmente tu aplicación. No necesitas ejecutar antes un ejemplo de terminal ni otro servicio. Para la CLI de red independiente, [instala una versión nativa de ACP](docs/RELEASES.md) y [configura el cliente y el servicio de escucha](docs/NETWORK.md).

**Compatibilidad con Linux:** Ubuntu x86-64 y ARM64 superaron las pruebas básicas de los paquetes nativos v0.2.1. El instalador de la suite v0.2.0 se probó en Arch x86-64; los ejecutables Linux v0.2.1 también mostraron su versión en Arch. Se espera que Omarchy funcione con los mismos requisitos (glibc 2.39+, Bash, curl, tar, coreutils y certificados CA), pero no se probó por separado. El comando de la suite instala únicamente la CLI opcional de ACP en su versión estable fijada; no inicia servicios ni publica un crate.

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## Qué puedes crear

**Una acción «Explicar este proyecto» en un editor.** Inicia un agente de programación ya instalado en el proyecto abierto y muestra su progreso junto a los archivos que lee el usuario. El editor no tiene que crear su propio selector de modelos ni gestionar el inicio de sesión del agente.

**Un paso de preparación de versiones que redacta, pero no publica.** Envía una solicitud puntual para resumir un cambio, recoge el texto y presenta el borrador a una persona. Tu flujo de trabajo decide qué hacer con el resultado y si concede alguna solicitud de permiso.

**Una herramienta compatible con más de un agente.** Empieza con el agente preferido de tu equipo y permite que otra persona configure la misma aplicación con otro ejecutable compatible. Mantienes la interfaz de la aplicación; las capacidades de cada agente pueden seguir siendo distintas.

<a name="use-it-from-rust"></a>
## Úsalo desde Rust

- [Abrir una sesión, enviar una instrucción y recoger las actualizaciones](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Usar un agente en un flujo de trabajo puntual](docs/WORKFLOW-HOSTS.md)
- [Compartir un agente configurado mediante una conexión de red autenticada](docs/NETWORK.md), una función opcional
- [Ejecutar una instalación de OpenCode](docs/NETWORK.md#opencode-native-api) mediante el adaptador nativo opcional

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## Ejemplo opcional para desarrolladores

Desde una copia local del repositorio, pide a un agente instalado que explique tu espacio de trabajo actual:

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Sustituye la ruta del ejecutable y los argumentos opcionales por el comando de inicio en modo ACP compatible con tu agente. El ejemplo usa tu sesión de shell existente y deniega las solicitudes de permiso. Consulta [la guía del ejemplo de terminal](docs/CLIENT-GUIDE.md#try-it) y [los comandos de inicio de agentes](docs/HARNESSES.md).

<a name="what-it-owns"></a>
Las solicitudes de permiso se deniegan por defecto. El crate es un cliente de protocolo, no un sandbox; inicia únicamente ejecutables de confianza. [Consulta el ámbito de la biblioteca y los comandos de prueba](docs/CLIENT-GUIDE.md#what-it-owns).

*Parte de [la infraestructura de agentes en equipo de Soulsteads](https://github.com/soulsteads/soulsteads); puedes utilizarla en una aplicación independiente.*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
