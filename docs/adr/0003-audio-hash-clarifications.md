<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR 0003: hash do áudio sem o quadro Xing/Info, e esclarecimentos

**Status: aceita** (2026-12-22).

Complementa o [ADR 0002](0002-track-identity.md) e **substitui uma regra dele**: a que conta o
quadro Xing/Info/LAME do MP3 como áudio. O resto do 0002 continua valendo.

## Contexto

O yt-dlp grava tags com `ffmpeg -c copy`, e o yit vai fazer o mesmo. O ffmpeg refaz o quadro
Xing/Info a cada cópia. Com esse quadro no hash, corrigir uma tag mudaria o hash, e a camada 2 do ADR
0002 falharia justamente nesse caso.

Ao implementar o hash (`ishell-audiohash`), também apareceram casos que o ADR 0002 não decide.

## Decisão

### O quadro Xing/Info/LAME fica fora do hash

Ele é um índice escrito pelo codificador, não som. Se o primeiro quadro do MP3 tem `Xing` ou `Info`
logo depois da *side info*, o quadro inteiro não entra. Só o primeiro quadro pode ser esse.

| | estéreo | mono |
|---|---|---|
| MPEG-1 | byte 36 do quadro | byte 21 |
| MPEG-2 e 2.5 | byte 21 | byte 13 |

Num quadro com CRC, a marca também pode estar 2 bytes adiante. O tamanho do quadro vem do cabeçalho
dele. Se não sobra nenhum outro quadro, não há hash.

**O prefixo continua `a1:`.** O ADR 0002 exige `a2:` quando uma regra muda, para não misturar hashes
diferentes. Aqui não há o que misturar: nenhum app calculou nem guardou um hash até hoje.

Vetores: [`0003-audio-hash-vectors.txt`](0003-audio-hash-vectors.txt). Os do ADR 0002 continuam todos
válidos, porque nenhum tem esse quadro.

### Casos sem definição

**Na dúvida, não há hash.** Um hash que falta pode ser calculado depois; um valor errado fica
gravado. Aceitar um destes casos no futuro não muda os hashes que já existem.

| Formato | Caso |
|---|---|
| MP3, AAC, FLAC | tags que o ADR 0002 não lista: APEv1, Lyrics3v1 e ID3v1 estendido (`TAG+`) |
| MP3 | índice VBRI (codificador Fraunhofer) no primeiro quadro |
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
- Editar as tags de um MP3 com `ffmpeg -c copy` não muda o hash.
- A exceção é o MP3 com bytes soltos antes do primeiro quadro: o ffmpeg os descarta, e o hash muda na
  primeira cópia.
