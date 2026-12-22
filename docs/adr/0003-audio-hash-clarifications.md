<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR 0003: esclarecimentos sobre o hash do áudio

**Status: proposta** (2026-12-22).

Complementa o [ADR 0002](0002-track-identity.md). Não muda nenhum valor que ele define, então o
prefixo continua `a1:`.

## Contexto

Ao implementar o hash (`ishell-audiohash`), apareceram casos que o ADR 0002 não decide.

## Decisão

**Na dúvida, não há hash.** Um hash que falta pode ser calculado depois; um valor errado fica
gravado. Aceitar um destes casos no futuro não muda os hashes que já existem.

### Casos recusados

| Formato | Caso |
|---|---|
| MP3, AAC, FLAC | tags que o ADR 0002 não lista: APEv1, Lyrics3v1 e ID3v1 estendido (`TAG+`) |
| Ogg, MP4, WAV | tag ID3v2 ou APEv2 antes do arquivo |
| Ogg, MP4 | bytes soltos depois do fim, como um ID3v1 |
| Ogg | dois fluxos de áudio ao mesmo tempo (um depois do outro é aceito) |
| Ogg | último fluxo sem a marca de fim: conta como arquivo cortado |
| WAV | mais de um chunk `data`, ou RIFF que declara mais bytes do que o arquivo tem |
| RF64 | tamanho do `data` diferente do que está no `ds64` |
| MP4 | arquivo que não começa com a caixa `ftyp` |

### Como um MP3 é reconhecido

O arquivo, já sem as tags, começa com um cabeçalho de quadro MPEG Layer III. Se não começa, vale
haver três quadros seguidos nos primeiros 64 KiB. Os bytes antes deles entram no hash, porque não
são tag. O AAC precisa começar com um cabeçalho ADTS.

### Arquivo cortado

Só dá erro quando a estrutura diz que falta algo. MP3, AAC e FLAC não dizem onde o áudio termina, e
os vetores do ADR 0002 têm quadros inventados, o que impede conferi-los. Um desses arquivos,
cortado no meio do áudio, recebe um hash, diferente do hash do arquivo inteiro.

## Consequências

- Um arquivo recusado continua sendo religado pelas outras camadas do ADR 0002.
- Um MP3 regravado com `ffmpeg -c copy` muda de hash: o ffmpeg refaz o quadro Xing/Info, que o ADR
  0002 conta como áudio. Editores de tags não mexem nele.
