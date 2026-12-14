# ishell-core

Core Rust compartilhado do ecossistema ishell: identidade de faixas, playlists
versionadas (CRDT), contas/chaves e protocolo social P2P. Consumido hoje pelo app
Android ([ishell-android](https://github.com/2gab/ishell-android), Kotlin, via
`uniffi`/`cargo-ndk`) e, no futuro, pela TUI desktop
([ishell](https://github.com/2gab/ishell)) diretamente como dependência Cargo. Licença:
GPL-3.0-or-later (repositório inteiro, inclusive código migrado de outros lugares — ver
LICENSE).

## Regras de workflow

- **Nunca commitar na `main`** (único commit já feito lá foi o bootstrap inicial do
  repositório). Todo trabalho novo é um branch por tarefa.
- Commits em [Conventional Commits](https://www.conventionalcommits.org/), em inglês.
- **Nunca dar push, abrir PR ou fazer merge.** Ao terminar uma tarefa: escrever o corpo
  do PR em `~/pr-<nome>.md` (não em `/tmp`, que se perde) e entregar ao usuário os
  comandos prontos para rodar (`git push -u origin <branch>`, `gh pr create ...`).
  Parar aí.
- Subagentes usados nesta tarefa só devem ler (sem Edit/Write/Bash de escrita).
- Todo arquivo novo (`.rs`, `.toml`, `.sh`, `.yml`, etc.) leva
  `SPDX-License-Identifier: GPL-3.0-or-later` nas primeiras linhas (comentário `//` em
  Rust, `#` em TOML/YAML/shell).
- **Migrações já mergeadas na `main` são imutáveis.** Nunca editar um arquivo
  `NNNN_*.sql` já mergeado (ex. `0001_init.sql`) — qualquer mudança de schema,
  mesmo numa tabela criada por uma migração antiga, é sempre uma migração NOVA
  (`NNNN+1_*.sql`), nunca uma edição retroativa. Bancos existentes já rodaram a
  migração antiga; editá-la não os alcança e só diverge do que `PRAGMA
  user_version` já marcou como aplicado.

## Instalação de ferramentas

**Não instalar nada** (`rustup target add`, `cargo install`, pacotes do sistema, NDK)
sem perguntar antes. Antes de propor instalação, verificar o que já existe:

```sh
rustc --version
rustup target list --installed
cargo ndk --version
ls ~/android-sdk/ndk/
```

Toolchain Rust gerenciado via `rustup` (não o pacote `rust` do pacman — conflitam entre
si). Versão do projeto fixada em `rust-toolchain.toml`, não via `rustup default`/
`rustup toolchain install` manual solto.

## Verificação obrigatória antes de considerar uma tarefa pronta

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Build Android

Via [`cargo-ndk`](https://github.com/bbqsrc/cargo-ndk), NDK em `~/android-sdk/ndk/`,
ABIs `arm64-v8a` (`aarch64-linux-android`) e `x86_64` (`x86_64-linux-android`, só
debug/emulador). `minSdk` 26. Bindings Kotlin gerados por um binário `uniffi-bindgen`
no próprio workspace (uniffi via proc-macros, sem UDL) — sem instalação global.
