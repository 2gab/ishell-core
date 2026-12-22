<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR 0004: onde começa o áudio de um MP3

**Status: aceita** (2026-12-22).

Substitui três pontos do [ADR 0003](0003-audio-hash-clarifications.md):

- "Como um MP3 é reconhecido", incluindo a regra de que os bytes antes do primeiro quadro entram no
  hash;
- a recusa de arquivos com índice VBRI;
- "só o primeiro quadro pode ser" um índice.

O resto do 0003 e do [0002](0002-track-identity.md) continua valendo. É um ADR novo, e não uma emenda,
porque muda regras de um ADR já aceito, como o 0003 fez com o 0002. Cada um continua dizendo o que foi
decidido na época.

## Contexto

Alguns MP3 têm bytes soltos antes do primeiro quadro: zeros que sobraram de uma tag, ou o fim de um
quadro cortado. O `ffmpeg -c copy`, usado para editar tags, descarta esses bytes e o índice VBRI. Com
eles no hash, a edição mudaria o hash. Com o VBRI recusado, o arquivo ficaria sem hash.

## Decisão

O áudio de um MP3 começa no **primeiro quadro confirmado que não é índice**. Nada antes dele entra no
hash.

### Quadro confirmado: 4 em sequência

Um quadro é confirmado quando ele e os 3 seguintes têm cabeçalhos MPEG Layer III válidos, cada um
exatamente onde o anterior termina, com a mesma versão e a mesma taxa de amostragem. A busca vai até
64 KiB depois das tags, como no ffmpeg.

Por que 4:

- **1 não prova nada.** Em 64 KiB de bytes ao acaso, uns 4 lugares parecem um cabeçalho.
- **2 é o que o ffmpeg exige.** Ao acaso, erra em 1 a cada 38 mil arquivos com 64 KiB de lixo.
- **3 falha depois do ffmpeg.** Se ele aceita 2 quadros falsos, copia-os e põe um quadro Info na
  frente. São 3 em sequência, e o lixo entraria no hash. O vetor
  `mp3-two-fake-frames-first-after-ffmpeg-copy` é esse caso.
- **4 resiste aos dois** e pede só uns 0,1 s de áudio.

Um arquivo curto demais para ter 4 quadros é aceito se começa com um quadro e todos os que cabem são
válidos. Isso só vale no começo do arquivo, sem bytes soltos antes.

### Índices

O VBRI é tratado como o Xing/Info: o quadro inteiro fica fora. A marca `VBRI` está sempre no byte 36 do
quadro. Se houver vários índices seguidos no começo, saem todos: o ffmpeg não percebe um índice que vem
depois de bytes soltos e põe outro na frente. Um índice depois do início do áudio conta como áudio.

### Prefixo

Continua `a1:`, pelo mesmo motivo do ADR 0003: nenhum app guardou um hash até hoje. Depois que algum
guardar, uma mudança destas exige `a2:`.

Vetores: [`0004-audio-hash-vectors.txt`](0004-audio-hash-vectors.txt). Os do 0002 e do 0003 continuam
todos válidos.

## Consequências

- Editar as tags de um MP3 com `ffmpeg -c copy` mantém o hash também nesses arquivos.
- MP3 em *free format* não tem hash: os quadros não declaram o tamanho, então não dá para
  confirmá-los.
- Também não tem hash o MP3 com mais de 64 KiB de bytes soltos no começo, ou com bytes soltos e menos
  de 4 quadros.
- Se um dos 4 primeiros quadros estiver danificado, o áudio conta a partir do primeiro trecho
  confirmado.
- Lixo com 3 quadros falsos em sequência não engana o cálculo, mas engana o ffmpeg. Na cópia feita por
  ele, os 3 falsos viram 4 com o índice, e o hash muda. Ao acaso, isso é desprezível: cerca de 2 em 10
  bilhões de arquivos com 64 KiB de lixo.
