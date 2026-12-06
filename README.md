# ishell-core

Core Rust compartilhado do [ishell](https://github.com/2gab/ishell): identidade de
faixas, playlists versionadas (CRDT), contas/chaves e o protocolo social P2P. Consumido
pelo [ishell-android](https://github.com/2gab/ishell-android) via `uniffi` + `cargo-ndk`
e, no futuro, pela TUI desktop diretamente como crate Rust.

## Licença

GPL-3.0-or-later. Veja [LICENSE](./LICENSE).

## Como compilar

```sh
cargo build
cargo test
```

Build para Android (quando o crate `core-ffi` existir) usa
[`cargo-ndk`](https://github.com/bbqsrc/cargo-ndk); veja `CLAUDE.md` para detalhes de
toolchain.
