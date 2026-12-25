# Caipirinha

Runtime em Rust (renderizador nativo em D3D12, tradução de shaders para DXIL, HLE, DirectStorage, upscalers e geração de quadros) com um launcher em PowerShell/WPF. Foco em NVIDIA RTX.

## Dois renderizadores

- **Nativo** (padrão): as funções gráficas do jogo são trocadas por outras escritas para o Direct3D 12 do PC. Usa bem menos CPU por quadro. Precisa de uma NVIDIA RTX e dos arquivos `Caipi/bin/native/render.pack`, `slim.pack`, `render.pipelines` e `render.drawn`.
- **Traduzido**: os comandos do console são traduzidos um a um. É o que o launcher usa em GTX, AMD, Intel, placas de até 4 GB e no Modo Batata (que desliga o Ray Tracing).

O launcher escolhe sozinho (`Test-UseNative` em `launcher.ps1`), e o programa volta para o traduzido se a placa não servir. A chave é `CAIPI_NATIVE_RENDER`.

## Estrutura

| Caminho | O que é |
|---|---|
| `launcher.ps1` | Launcher (WPF). Configura tudo e abre o jogo. |
| `Caipirinha.cmd` / `Jogar-Direto.cmd` | Abrem o launcher, ou o jogo direto, sem janela de console. |
| `launcher-exe/` | Código do `Launcher.exe` (C#). Para compilar, rode `build-exe.cmd`. |
| `pgo-builder.ps1` | Instala as dependências (VS Build Tools e Rust) e compila as builds PGO, AVX2 e Fat LTO. |
| `caipi-env.txt` | Chaves `CAIPI_*` que o launcher passa ao `caipi.exe`. |
| `bindings.ini` | Teclas padrão dos controles estilo PC. |
| `montar-zip.ps1` | Compila e monta o zip para distribuir. |
| `LEIA-ME.txt` | Instruções que vão no zip. |
| `LICENCAS-DE-TERCEIROS.txt` | Avisos do código e das bibliotecas de outros autores. |
| `src/` | Workspace Rust: `apps/caipi` (o `caipi.exe`) e `crates/caipi-*` (o renderizador nativo é o `caipi-native`). |
| `src/docs/` | Referência das variáveis de ambiente e dos controles. |
| `src/shaders/` | Shaders HLSL de substituição, por hash. |

## Compilar

Requisitos: Visual Studio 2022 Build Tools (C++ e Windows SDK) e o Rust da versão fixada em `src/rust-toolchain.toml`.

```bat
call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
cd src
cargo build --release -p caipi
```

O launcher também compila sozinho, pelo `pgo-builder.ps1` (modos `Native`, `Gen` e `Use`). Para distribuir, use `-Cpu x86-64-v3`: serve em qualquer CPU com AVX2.

## Pasta de execução

O launcher procura o executável em `Caipi\bin\caipi.exe`, ao lado do `launcher.ps1`, e grava os logs em `Caipi\logs`. A pasta `Caipi\` não fica no repositório. O mesmo vale para o `launcher-config.json`, gerado na primeira execução.

Também ficam de fora, de propósito: música do launcher (ele funciona sem ela), executáveis, bibliotecas de terceiros, dados do renderizador nativo, caches e logs.
