<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ADR 0002: identidade das faixas neste aparelho

**Status: aceita** (2026-12-22).

Não confundir com o ADR 0002 do `ishell-android` (`0002-identity-vs-sources.md`), que continua
valendo: ele trata da identidade **entre** aparelhos. Este trata de reencontrar, **no mesmo
banco**, uma faixa cujo arquivo mudou.

## Contexto

Regra do projeto: o usuário nunca perde uma playlist. Cada item guardava o ID da gravação e uma
cópia de título, artista, álbum e duração. Isso falhava em cinco casos:

1. Faixa sem tags nunca era religada.
2. Em coletâneas, o artista da faixa era comparado com o do álbum, e não religava.
3. Quando uma URI passava a ser de outra música, o item passava a tocar essa outra. O número da
   URI do MediaStore não vale em outro aparelho, então um backup importado caía nisso.
4. Um MBID acrescentado a um arquivo já indexado era ignorado.
5. Havendo dois candidatos iguais, o mais antigo era escolhido em silêncio.

## Decisão

### Retrato

`track_identity` guarda um retrato por faixa usada numa playlist, na fila ou no histórico: tags,
duração, MBID, hash do áudio, fonte, URI, caminho e tamanho. Itens e plays apontam para ele.

- É gravado quando a faixa entra e atualizado logo antes de a gravação sair da biblioteca.
- Religar o retrato religa tudo que aponta para ele, em todos os commits.
- Um retrato que já foi religado não é reaproveitado por itens novos. Assim, corrigir uma religação
  errada nunca leva junto itens que estavam certos.
- Retratos nunca são fundidos. Só são apagados quando o usuário apaga o histórico de escuta e nada
  mais usa o retrato: não pode sobrar rastro do que foi ouvido.
- É local. O que circula entre aparelhos continua sendo a `RecordingRef`, que pode ser derivada
  dele.

### Camadas

| Ordem | Prova | Religa sozinha |
|---|---|---|
| 1 | MBID igual | sim |
| 2 | hash do áudio igual | sim |
| 3 | título, artista, álbum e duração (±2 s) | se houver um só candidato |
| 4 | mesma fonte, mesmo caminho e mesmo tamanho | se houver um só candidato |

- Nas camadas 1 e 2, uma diferença de duração maior que 10 s é dúvida.
- Dúvida numa camada impede as mais fracas de decidir.
- Com dúvida, o item fica indisponível, e a API lista os candidatos com o motivo.
- Textos que os apps põem no lugar de uma tag ausente (`unknown title`, `<unknown>`…) não são
  prova de nada.
- A URI do MediaStore nunca é prova.

### A mesma URI com outro conteúdo

Se tamanho ou data mudam, a gravação só é atualizada quando há sinal de que é a mesma faixa: hash
ou MBID igual, ou duração compatível junto com título ou artista. Senão, vira outra gravação.

Na dúvida, prefere-se um item indisponível, que se recupera, a um item que toca a música errada.

### Hash do áudio

Um texto: `a1:` seguido do SHA-256, em 64 dígitos hexadecimais minúsculos, dos **bytes de áudio
como estão no arquivo**, sem as tags. Nada é decodificado.

| Formato | Bytes que entram, na ordem do arquivo |
|---|---|
| MP3, AAC (ADTS) | o arquivo sem as tags do início e do fim |
| FLAC | idem, e só o que vem depois do último bloco de metadados |
| Ogg (Vorbis, Opus, FLAC) | os pacotes de áudio, sem a estrutura das páginas |
| MP4, M4A | o conteúdo de cada caixa `mdat` do primeiro nível |
| WAV | o conteúdo do chunk `data` |

**Tags do início:** ID3v2 e APEv2, quantas houver. **Tags do fim:** ID3v1, APEv2, Lyrics3v2 e
ID3v2 com rodapé, em qualquer ordem, até não sobrar nenhuma.

- ID3v2: o tamanho é *syncsafe* e não conta o cabeçalho de 10 bytes nem o rodapé de 10 (bit `0x10`).
- APEv2: o tamanho conta o rodapé de 32 bytes, mas não o cabeçalho de 32 (bit 31).
- Lyrics3v2: termina em seis dígitos de tamanho e `LYRICS200`; esses 15 bytes não estão no tamanho.
- O quadro Xing/Info/LAME do MP3 conta como áudio.

**Ogg:** só os fluxos cujo primeiro pacote é Vorbis, Opus ou FLAC. Não entram os pacotes de
cabeçalho: 3 no Vorbis, 2 no Opus e, no FLAC, o primeiro mais os que ele declara. Se o FLAC declarar
0, são cabeçalho todos até o primeiro que começa com `0xFF`. Paginação, número de sequência e CRC
não entram, porque mudam quando o comentário muda de tamanho.

**MP4:** tamanho 1 usa o campo de 64 bits; tamanho 0 vai até o fim do arquivo. Vale para arquivos
fragmentados.

**WAV:** o byte de alinhamento não entra. Em RF64, o tamanho vem do `ds64`.

**Não há hash** quando não sobra nenhum byte, quando o arquivo termina antes do que a estrutura
declara ou quando o formato não está na tabela. Um arquivo sem áudio não pode ser igual a outro.

Acrescentar um formato não muda o prefixo. Mudar a regra de um que já existe exige `a2:`. O core
compara o texto inteiro, então hashes de versões diferentes nunca são iguais.

Vetores de teste: [`0002-audio-hash-vectors.txt`](0002-audio-hash-vectors.txt).

### Uma só implementação do hash

O cálculo **não** será escrito em cada app. Haverá uma implementação única em Rust, numa crate
separada neste workspace (nome provisório: `ishell-audiohash`):

- lê só a estrutura do arquivo e não decodifica áudio;
- é exposta ao Android pelo uniffi e usada diretamente pelo desktop;
- precisa passar em todos os vetores.

O `ishell-core` não depende dela e continua sem dependência de áudio: recebe o texto, guarda e
compara. A crate é a próxima etapa (C2). Até lá, o core aceita o hash e ninguém o envia.

## Consequências

- Renomear, mover ou editar tags não perde a faixa, desde que o hash já tenha sido calculado.
- Reconverter o arquivo muda o hash; a faixa volta pelos metadados.
- Calcular o hash lê o arquivo inteiro. Por isso ele pode chegar depois do scan.
- Cópias iguais sem MBID nem hash deixam de ser religadas sozinhas.
- Trocar título e artista de uma vez, sem hash, deixa o item como candidato.
- Retratos de faixas removidas ficam no banco.

## Alternativas descartadas

- **Colunas em cada item:** cada commit guarda a lista inteira, então o retrato se repetiria
  centenas de vezes, e um hash que chega depois reescreveria o histórico.
- **Hash do arquivo inteiro:** mais simples, mas muda a cada edição de tag.
- **Hash calculado em cada app:** duas implementações divergiriam em algum formato, e uma playlist
  levada do celular para o PC não religaria.
- **Hash do áudio decodificado:** depende do decodificador, e exigiria um no core.
- **Impressão acústica (Chromaprint):** reconhece o arquivo reconvertido, mas exige áudio
  decodificado e um limiar ainda não medido. Fica para outra etapa, como fonte de candidatos.
