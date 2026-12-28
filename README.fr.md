# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

Ce document est la traduction française du [README anglais](README.md), qui fait référence.

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**Intégrez des agents de programmation existants à votre application Rust.**

Soulsteads ACP est une bibliothèque cliente Rust pour l’Agent Client Protocol (ACP). Construisez un éditeur, un outil en ligne de commande ou un workflow autour d’un agent de programmation compatible déjà installé, sans écrire votre propre client de protocole. Démarrez des sessions, envoyez des prompts et diffusez la progression à votre application. Utilisez votre propre agent ou adaptateur compatible ACP et votre propre authentification au modèle ; aucun service Soulsteads supplémentaire, environnement d’exécution de modèle ni plateforme de chat n’est nécessaire.

[Ajouter le SDK publié](#add-acp-to-your-app) · [Se connecter depuis Rust](#use-it-from-rust) · [Agents pris en charge](docs/HARNESSES.md) · [Exemple facultatif pour développeurs](#try-it)

<a name="add-acp-to-your-app"></a>
## Ajouter ACP à votre application

[Ajoutez le SDK publié à votre projet Cargo](docs/CLIENT-GUIDE.md#install-the-sdk), puis configurez l’agent compatible ACP que votre application utilisera réellement. Aucun exemple de terminal ni autre service ne doit être lancé au préalable. Pour la CLI réseau distincte, [installez une version native d’ACP](docs/RELEASES.md) et [configurez votre client et votre listener](docs/NETWORK.md).

**Compatibilité Linux :** les tests de bon fonctionnement des paquets natifs v0.2.1 ont réussi sous Ubuntu x86-64 et ARM64. L’installateur de la suite v0.2.0 a été testé sous Arch x86-64 ; les exécutables Linux v0.2.1 y ont également affiché leur version. Omarchy devrait fonctionner avec les mêmes prérequis (glibc 2.39+, Bash, curl, tar, coreutils et certificats CA), mais n’a pas été testé séparément. La commande de la suite installe uniquement la CLI ACP facultative dans la version stable épinglée ; elle ne démarre aucun service et ne publie aucun crate.

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## Ce que vous pouvez créer

**Une action « Expliquer ce projet » dans un éditeur.** Lancez un agent de programmation déjà installé dans le projet ouvert et affichez son avancement à côté des fichiers que lit l’utilisateur. L’éditeur n’a pas à développer son propre sélecteur de modèles ni à gérer l’authentification de l’agent.

**Une étape de préparation de release qui rédige, mais ne publie pas.** Envoyez une demande ponctuelle pour résumer un changement, récupérez le texte et soumettez le brouillon à la validation d’une personne. Votre workflow détermine que faire du résultat et s’il faut accepter une demande d’autorisation.

**Un outil compatible avec plusieurs agents.** Commencez par l’agent préféré de votre équipe, puis permettez à une autre personne de configurer la même application avec un autre exécutable compatible. L’interface de l’application reste la même ; les capacités propres à chaque agent peuvent néanmoins différer.

<a name="use-it-from-rust"></a>
## Utilisation depuis Rust

- [Ouvrir une session, envoyer un prompt et recueillir les mises à jour](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Utiliser un agent pour un workflow ponctuel](docs/WORKFLOW-HOSTS.md)
- [Partager un agent configuré via une connexion réseau authentifiée](docs/NETWORK.md), fonctionnalité optionnelle
- [Lancer un exécutable OpenCode installé](docs/NETWORK.md#opencode-native-api) via l’adaptateur natif optionnel

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## Exemple facultatif pour développeurs

Depuis une copie locale du dépôt, demandez à un agent installé d’expliquer votre espace de travail actuel :

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Remplacez le chemin de l’exécutable et les arguments facultatifs par la commande de lancement ACP prise en charge par votre agent. L’exemple utilise votre authentification shell existante et refuse les demandes d’autorisation. Consultez [le guide de l’exemple de terminal](docs/CLIENT-GUIDE.md#try-it) et [les commandes de lancement des agents](docs/HARNESSES.md).

<a name="what-it-owns"></a>
Les demandes d’autorisation sont refusées par défaut. Le crate est un client de protocole, pas un bac à sable ; ne lancez que des exécutables de confiance. [Consultez le périmètre de la bibliothèque et les commandes de test](docs/CLIENT-GUIDE.md#what-it-owns).

*Fait partie de [l’infrastructure d’équipes d’agents Soulsteads](https://github.com/soulsteads/soulsteads) ; utilisable dans une application indépendante.*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
