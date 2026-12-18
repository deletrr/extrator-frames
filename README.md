# Extrator de Frames (`.exe` em Rust)

Aplicação desktop nativa para Windows desenvolvida em **Rust** (`eframe`/`egui`) para extração ultrarrápida de frames (`.jpg`) distribuídos uniformemente ao longo da duração total de vídeos, sem playback de vídeo, com suporte a **extração em lote**, **aceleração por hardware (CPU/GPU)** e **Multi-GPU**.

---

## Recursos Principais

- **Distribuição Uniforme de Frames**: defina qualquer quantidade de frames (por presets rápidos ou campo numérico personalizado). Por exemplo, ao pedir **60 frames** de um vídeo de **60 segundos**, o aplicativo extrai **1 frame por segundo** ao longo de todo o vídeo.
- **Sem Playback**: interface leve e direta, focada em produtividade.
- **Seletores de Arquivos e Pastas**:
  - **Modo Vídeo Único**: selecione um vídeo específico.
  - **Modo Extração em Lote**: selecione vários vídeos ou uma pasta inteira (com opção de incluir subpastas) e configure quantos vídeos processar em paralelo.
- **Organização Automática e Nome Base Personalizado**: dentro da pasta de destino selecionada, cria automaticamente uma subpasta com o **nome resumido e sanitizado** do vídeo (até 32 caracteres, sem colisões) e salva os frames em `.jpg`. Você também pode definir um **nome base personalizado** para as imagens (ex.: `cena_0001.jpg`) ou deixar em branco para usar o padrão (`frame_0001.jpg`).
- **Formatos de Vídeo Suportados**:
  `mp4`, `mkv`, `avi`, `mov`, `wmv`, `flv`, `webm`, `m4v`, `mpg`, `mpeg`, `ts`, `mts`, `m2ts`, `3gp`, `ogv`, `vob`, `asf`.
- **Controle Inteligente de Recursos (Automático)**: analisa resolução, bitrate, tamanho e codec de cada vídeo (**Leve**, **Médio** ou **Pesado**). Vídeos pesados (4K/alta taxa) são processados **1 por vez** com threads limitadas e prioridade `BELOW_NORMAL` para não travar o PC, enquanto vídeos leves rodam em paralelo automaticamente.
- **Desempenho Máximo (Estratégia Híbrida)**:
  - **Fast-seek paralelo (`rayon`)**: para extrações esparsas (ex.: 60 frames de um vídeo de 10 minutos), busca e decodifica apenas os instantes exatos em paralelo.
  - **Passagem única multi-thread**: para extrações densas (ex.: 1 frame por segundo), usa decodificação contínua otimizada.
- **Aceleração por Hardware (CPU, GPU e Multi-GPU) com Fallback Automático**:
  - Detecta automaticamente os aceleradores disponíveis no PC (`d3d11va`, `dxva2`, `cuda`, `qsv`, `vulkan`) e faz fallback automático para `CPU (Multi-thread)` se alguma GPU não suportar o codec.
  - **Multi-GPU**: detecta múltiplas GPUs no Windows e distribui os frames (em vídeo único esparso) ou os vídeos (em lote) entre todas as GPUs disponíveis.
- **Interface Responsiva**: layout em cards com barra de ações e progresso fixa no rodapé, tipografia legível e adaptação automática ao tamanho da janela.

---

## Requisitos e Portabilidade

O `extrator.exe` utiliza `ffmpeg.exe` e `ffprobe.exe` para decodificação e análise dos vídeos. Para rodar em **qualquer PC Windows** sem instalar nada:

1. Coloque `extrator.exe`, `ffmpeg.exe` e `ffprobe.exe` na **mesma pasta** (ou em uma subpasta `bin/`), **ou** tenha o FFmpeg no `PATH` do sistema.
2. Execute `extrator.exe`.

---

## Como Compilar a partir do Código-Fonte

### Pré-requisitos
- [Rust](https://www.rust-lang.org/tools/install) (toolchain `stable-x86_64-pc-windows-msvc`)
- Visual Studio Build Tools (C++ x64)
- `ffmpeg.exe` e `ffprobe.exe` (para execução e testes)

### Comandos

```powershell
# Executar testes unitários
cargo test

# Compilar versão release otimizada
cargo build --release
```

O executável será gerado em `target/release/extrator.exe`.

---

## Estrutura do Projeto

- `Cargo.toml` — dependências (`eframe`, `rfd`, `rayon`, `walkdir`, `serde`, `serde_json`, `num_cpus`) e perfil de otimização release.
- `src/main.rs` — ponto de entrada da aplicação Windows GUI (`windows_subsystem = "windows"`).
- `src/app.rs` — interface gráfica em `egui` (modos único/lote, seletores, presets e campo personalizado de frames, aceleração, Multi-GPU, progresso e log).
- `src/extractor.rs` — motor de extração híbrido, detecção de GPUs/hwaccels, fallback automático, sanitização de nomes e testes unitários.
