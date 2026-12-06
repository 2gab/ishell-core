# ADR 0001: crypto provider do `rustls` (aws-lc-rs vs ring)

**Status: proposta** — não é decisão encerrada; pendente de aprovação antes de
adicionar `rustls`/`iroh` de verdade ao workspace.

## Contexto

`ishell-core` ainda não depende de `rustls` nem de `iroh`. Mas o plano do núcleo
compartilhado (identidade de faixas via AcoustID, transporte P2P via `iroh`) vai
precisar de TLS em dois lugares: chamadas HTTP comuns (ex. `reqwest` para o
lookup do AcoustID) e o transporte QUIC do `iroh`. O `rustls` precisa de um
*crypto provider* — hoje existem dois mantidos oficialmente: `aws-lc-rs` e
`ring`. Esta ADR compara os dois pensando especificamente no Android via
`cargo-ndk` e no uso pelo `iroh`.

**Correção de premissa**: o `iroh` atual não depende de `quinn` diretamente —
desde a v0.96 ele usa [`noq`](https://github.com/n0-computer/noq) ("number 0
QUIC"), um hard fork do `quinn` mantido pela própria n0
([anúncio](https://www.iroh.computer/blog/noq-announcement)). `noq` continua
rodando sobre `rustls` com o mesmo mecanismo de seleção de provider.

## Comparação

| Critério | `aws-lc-rs` | `ring` |
|---|---|---|
| Default do `rustls` | Sim, desde a 0.23 ([docs.rs/rustls, seção "Crate features"](https://docs.rs/rustls/latest/rustls/#crate-features), consultado 2026-12-06: feature `aws_lc_rs`, "enabled by default") | Não — feature `ring`, precisa desabilitar o default |
| Default do `reqwest` 0.13+ | Sim (seção 9 de `docs/core.md` no `ishell-android`, confirmado via [discussão oficial do reqwest](https://github.com/seanmonstar/reqwest/discussions/2906)) | Não |
| **Default do `iroh`/`noq` (relevante aqui)** | Não | **Sim** — `iroh` 1.6.0: `default = [..., "tls-ring"]`; `noq-proto`: `default = ["rustls", "ring", ...]` (Cargo.toml de ambos, branch `main`, consultado 2026-12-06) |
| Cross-compile com `cargo-ndk` (medido nesta ADR) | **Compila limpo** contra o NDK r28.2.13676358 via `cargo-ndk`, sem workaround — confirma a hipótese do `docs/core.md` (o problema do Termux era o clang *não-NDK*, não o Android em si) | Compila limpo, mais simples (sem CMake) |
| Toolchain nativo exigido | `cmake` (build do `aws-lc-sys`); `go` também presente no ambiente testado, não confirmado se é exigido ou só disponível | Só um compilador C via a crate `cc` — nenhum CMake/Go |
| Tamanho (binário Android de teste, arm64-v8a, release, `lto`+`codegen-units=1`+`strip`+`opt-level=z`, medido nesta ADR com um crate descartável fora do workspace) | **1 394 960 bytes** | **808 408 bytes** (≈42% menor) — nota: é o binário inteiro (std + runtime), não o delta isolado da lib de crypto, mas a direção (aws-lc-rs mais pesado) deve se manter |
| Suporte a key exchange pós-quântico (`X25519MLKEM768`) | Sim | **Não** — `rustls::crypto::ring::default_provider()` está `deprecated` na 0.23.48 com a mensagem exata "no support for post-quantum algorithms" (warning observado direto no build desta ADR) |
| Maturidade/manutenção | Mantido pela AWS, cobertura ampla de algoritmos modernos (inclusive híbridos PQ) | Mantido majoritariamente por Brian Smith, escopo mais conservador — reflexo direto do ponto anterior |
| FIPS | Tem modo FIPS opcional (feature `aws-lc-rs-fips` propagada pelo `noq-proto`) | Não tem | — irrelevante para este projeto, só citado por completude, como pedido |

## Achado mais relevante: o próprio `iroh` está mudando disso agora

[n0-computer/iroh#4747](https://github.com/n0-computer/iroh/issues/4747)
("feat(iroh-relay): allow building iroh-relay server with tls-aws-lc-rs for
X25519MLKEM768"), aberta em 2026-12-04 (há 2 dias no momento desta pesquisa) e
ainda aberta: o autor relata que endpoints `iroh` com `tls-aws-lc-rs` +
`rustls/prefer-post-quantum` já negociam `X25519MLKEM768` ponta-a-ponta sobre
QUIC com sucesso, motivado pelo "recent NSA advisory on 256-bit elliptic
curves and harvest-now-decrypt-later risk" — mas o `iroh-relay` oficial ainda
chama `rustls::crypto::ring::default_provider()` direto no código e força
`ring`, então hoje fica limitado a `X25519` clássico mesmo quando o cliente
suportaria o híbrido PQ. Ou seja: **o ecossistema `iroh` está em transição viva
de `ring` (default atual) para `aws-lc-rs` (motivado por PQ)**, não uma escolha
estável de longo prazo.

Achado relacionado, também do próprio `rustls`:
[rustls/rustls#1877](https://github.com/rustls/rustls/issues/1877) — habilitar
`ring` e `aws-lc-rs` ao mesmo tempo (ex. por união de features de dependências
diferentes) causa *panic* em runtime em vez de erro de compilação, porque o
`rustls` não consegue decidir qual provider instalar como default. Isso é um
risco concreto para o `ishell-core`: se `rustls` (via `reqwest`, para
AcoustID) e `iroh`/`noq` (via `rustls`, para o transporte P2P) acabarem
pedindo providers diferentes pela união de features do Cargo, o binário final
pode nem compilar de forma previsível ou pior, panicar só em alguns caminhos
de inicialização.

## Decisão (proposta)

**Usar `ring` como provider por padrão em todo o workspace do `ishell-core`**,
escondido atrás da mesma preocupação de "não vazar o tipo da dependência"
já aplicada ao `p2panda-core` no `docs/core.md` do `ishell-android` — ou seja,
onde o `ishell-core` configurar `rustls` manualmente (ex. para o `reqwest` do
lookup do AcoustID), fixar `ring` explicitamente (`default-features = false`,
feature `ring`) em vez de aceitar o default do `reqwest`/`rustls`
(`aws-lc-rs`), e não habilitar a feature `tls-aws-lc-rs` do `iroh`/`noq`.

Motivo: hoje o `iroh`/`noq` (o maior consumidor de `rustls` que o
`ishell-core` vai ter) já roda em `ring` por padrão; convergir nosso próprio
uso de `rustls` para o mesmo provider evita ter as duas libs de crypto
linkadas ao mesmo tempo no `.so` (tamanho, e o risco de panic do
rustls#1877 acima) e é a opção mais simples de cross-compilar (sem CMake). O
custo de tamanho de `aws-lc-rs` medido aqui (~42% maior nesse binário de
teste) reforça a escolha para um `.so` que já é sensível a tamanho.

**Gatilho explícito para revisitar esta decisão**: quando
n0-computer/iroh#4747 for resolvida (ou o `iroh` mudar seu próprio default
para `tls-aws-lc-rs`) — nesse ponto a motivação de segurança (resistência a
"harvest now, decrypt later" via key exchange pós-quântico) passa a valer
igualmente para o `ishell-core`, e a troca já terá sido validada em produção
pelo próprio `iroh`. Não é uma decisão para reabrir por iniciativa própria
antes disso.

## O que não foi medido

- O delta de tamanho isolado de cada provider dentro do `.so` real do
  `ishell-core-ffi` (o spike mediu um binário de teste próprio, fora do
  workspace, não commitado, com `rustls` sozinho — ainda não há código no
  `core`/`core-ffi` que use TLS).
- `noq`/`iroh` de verdade compilando para Android (o spike testou só
  `rustls` + cada provider isoladamente, não o `iroh` inteiro).
- Qualquer coisa em `x86_64`: o spike mediu só `arm64-v8a`, a única ABI que
  de fato é publicada (`armeabi-v7a` fora, `x86_64` só debug/emulador).

## Fontes

- [docs.rs/rustls — Crate features](https://docs.rs/rustls/latest/rustls/#crate-features) (consultado 2026-12-06)
- [reqwest v0.13.0-rc.1 — discussão oficial](https://github.com/seanmonstar/reqwest/discussions/2906)
- [iroh — noq, noq, who's there?](https://www.iroh.computer/blog/noq-announcement)
- [github.com/n0-computer/iroh, `iroh/Cargo.toml`, branch `main`](https://github.com/n0-computer/iroh/blob/main/iroh/Cargo.toml) (versão 1.6.0, consultado 2026-12-06)
- [github.com/n0-computer/noq, `noq-proto/Cargo.toml`, branch `main`](https://github.com/n0-computer/noq/blob/main/noq-proto/Cargo.toml) (consultado 2026-12-06)
- [n0-computer/iroh#4747](https://github.com/n0-computer/iroh/issues/4747) (aberta 2026-12-04)
- [rustls/rustls#1877](https://github.com/rustls/rustls/issues/1877)
- Medição própria: crate descartável `tls-size-test` (fora do workspace, não
  commitado), `rustls = "0.23"` (resolvido para 0.23.48) com cada provider,
  cross-compilado para `aarch64-linux-android` via `cargo-ndk` com o NDK
  r28.2.13676358, profile `release` igual ao do `core-ffi`
  (`lto`+`codegen-units=1`+`strip`+`opt-level="z"`).
