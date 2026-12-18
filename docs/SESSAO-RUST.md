# Passagem: DomGlass em Rust (2026-12-18)

Leia antes: `docs/PLANO-RUST.md`, `HANDOFF.md`, `README.md`.

## Decisões do Eduardo
- Tudo num repo só: `rust/` dentro do DomGlass, com as crates do rustyfiles copiadas (commit `a780ffc`, MIT, crédito em `rust/LICENSE-rustyfiles` e `rust/UPSTREAM.md`). O app de macOS ficou de fora.
- A Fase 0 (medir o C#) foi cancelada. Os interruptores `DOMGLASS_SEM` e `tools/medir-ram.ps1` estão na branch `fase0-medicao`, sem merge.
- Começar pela barra com vidro (`rf-glass`). O visual de referência são os prints e GIFs do WacOS; o código do WacOS não pode ser usado (licença).
- Testes: janela sempre no monitor secundário (1920x1080 em 836,-1080). O principal ele usa. Nada de mouse nem de teclado simulado.

## Estado
- Branch `rust-barra`, com `rust/` ainda sem commit.
- Rust 1.100.1 instalado. O registro do VS Build Tools ficou quebrado (o `vswhere` não acha nenhuma instância), mas o MSVC 14.44 e o SDK (`D:\Windows Kits\10`) estão no disco. Compilar sempre carregando o vcvars: `%TEMP%\rf-build.cmd` (vcvars64 + `cargo build --release -p rf-app --bin rustyfiles`), 14 min na primeira vez.
- Exe: `rust\target\release\rustyfiles.exe` (94 MB). Para testar sem tocar nas configurações dele: `RUSTYFILES_CONFIG_DIR=<pasta vazia>` e `RUSTYFILES_MULTI_INSTANCE=1`.

## Medições (1 rodada cada)
| | Janela na tela | RAM privada |
|---|---|---|
| DomGlass C# | 1,8–2,7 s | 309–407 MB |
| rustyfiles, explorador | 511 ms | 88 MB (10 s) / 95 MB (30 s) |
| rustyfiles `--dock` | 355 ms | 131 MB (10 s) / 158 MB (30 s) |

## Achado principal
O rustyfiles já tem um shell (`--shell`/`--dock`): dock de vidro, Iniciar com busca, bandeja (`trayhost`), Alt+Tab, tecla Win e o esconder da barra do Windows com guarda. A recomendação é montar o DomGlass em cima disso (barra no topo, vários monitores, o visual dele) em vez de escrever do zero.

## Virada de 2026-12-18 (2ª sessão): app próprio, sem fork
- O Eduardo **rejeitou** montar em cima do shell do rustyfiles. O DomGlass Rust é código próprio, porte do C# (`src/*.cs`).
  Base: rustyfiles (MIT, peças isoladas como o `rf-glass`, com crédito) + WacOS (só visual).
- Interface: **Win32 + Direct2D/DirectWrite + DirectComposition** (windows-rs). Nada de GPUI.
- `rust/` agora tem só `crates/rf-glass` (cópia sem alteração) e `crates/domglass`. A cópia inteira do rustyfiles foi
  movida para `D:\Projetos
ustyfiles-ref` (consulta, fora do repo).
- O `--dock` do rustyfiles **aparecia** no secundário; ele abre também no principal. A barra do Windows escondida no
  principal é do DomGlass C# (o rustyfiles não escondeu nada).

## Estado do porte
| Peça C# | Rust | Situação |
|---|---|---|
| ShellWindow (AppBar, vidro) | `bar.rs` | feito: AppBar no topo, `rf-glass` atrás, DirectComposition na frente |
| TopBar | `bar.rs` | parcial: ≡, título da janela ativa, relógio pt-BR. Faltam menu, bandeja, mídia, bateria, som/rede, sino |
| Dock + WindowList + Pins | `dock.rs`, `winlist.rs` | parcial: fixados da barra do Windows + abertos (1 por exe, ordem estável), ponto e pílula, clique (abrir/focar/alternar/minimizar), separador, esconde sozinho com deslize de 230 ms. Faltam miniaturas, menu do botão direito, arrastar para reordenar, ordem salva, Launchpad |
| Search, Launchpad, ControlCenter, Notifications, Tray, Previews, FileIndex, WinKey, Settings | — | a fazer |

Primeira medição da barra (1 rodada, release, só secundário): na tela em 134–177 ms após o `main`, 84 MB de RAM
privada estável (3 s e 10 s), exe com 826 KB. O C# usa de 309 a 407 MB.
Rodar: `rust\target\release\domglass.exe --monitor 1500,-500 --seconds 20` (só no secundário, fecha sozinho).
Compilar: `%TEMP%\dg-cargo.cmd build --release -p domglass` (vcvars + cargo; 33 s).
Prints: `%TEMP%
f-shots\lado-a-lado-barra.png` (WacOS x nosso, mesmo fundo).

Barra + dock (1 rodada, release, só secundário): na tela em 537 ms após o `main` (os ícones e os atalhos resolvidos
por COM pesam; não medido em separado), 110 MB de RAM privada estável. `--dock-shown` deixa o dock fixo para prints.
Print: `%TEMP%\rf-shots\lado-a-lado-dock.png`.

## Paridade com o C# (2026-12-18, 2 agentes Sonnet + merge)
Portado: barra completa (menu ≡, título, bandeja com `--tray-host`, mídia, bateria, som/rede, sino), Central de controle,
Notificações, dock completo (menu, reordenar, miniaturas, ordem salva), busca + índice de arquivos, Launchpad, tecla Win,
configurações no mesmo `settings.json` do C#, instância única, `--exit`, `--open`, `--startup`, `--selftest`,
esconder a barra do Windows (`--restore-taskbar` devolve). 95 testes; `--selftest` 0.
Faltando (todos com `// ponytail:` no código): menus nativos em vez de vidro, tooltips, animações de painel,
fallback do Windows Search antes do 1º índice, host da bandeja não repassa ícones ao explorer.
RAM: 161 MB (secundário, sem índice) a 177 MB (normal, dois monitores, 6 s); o C# medido hoje: 126 MB privados. Investigar.
Backup do settings.json antes do primeiro uso real: `%APPDATA%\DomGlass\settings.backup-antes-rust-2026-12-18.json`.

## Próximo passo
Terminar a TopBar (menu ≡, bandeja, mídia, som/rede, sino) e depois o Dock. Medir a RAM a cada peça. Ainda não
medido: quanto dos 84 MB é o motor do vidro (D3D + captura). Para saber, rodar uma vez sem `rf_glass::attach`.
