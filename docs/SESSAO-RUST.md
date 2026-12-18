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


## Passagem detalhada (2026-12-18, noite) — LER PRIMEIRO se o contexto acabou
O Eduardo foi dormir (24 h acordado) e deu liberdade total. Pedidos, em ordem de prioridade dele:
1. **Animações bem feitas em tudo** (prioridade número 1): app abrindo/fechando/minimizando a partir do dock (ida e volta,
   tipo "genie"/escala do Mac), dock subindo/descendo com mola, transições de tela (busca, Launchpad, painéis, explorer,
   troca de filtro/pasta), hover, seleção que desliza, rolagem com inércia. Seguir o vsync do monitor (120/144 Hz), curvas de
   mola estilo iOS, nunca salto. Hoje o dock usa timer de 16 ms + ease-out cúbico (dock.rs `slide`/`step`): trocar por vsync
   (DCompositionWaitForCompositorClock ou DwmFlush numa thread) e mola.
2. **Ícones Lucide** (https://lucide.dev, ISC) em todo ícone de UI, traço fino e delicado. Memória: `icones-lucide`.
3. **Explorer próprio** no estilo visual da busca (vidro, lista, painel de detalhes, Lucide): barra lateral (Favoritos,
   Discos, Recentes), abas, caminho clicável, lista/ícones/colunas, Quick Look no espaço, busca na pasta, copiar/mover/
   renomear/lixeira; abre pelo dock, pela busca ("abrir local") e pelo ≡. Referência de listagem: `D:\Projetos\rustyfiles-ref`
   (MIT, copiar com crédito); WacOS só visual.
4. **Busca estilo Spotlight**: filtros (Tudo, Apps, Arquivos, Pastas, Documentos, Imagens, Configurações; data; local),
   atalhos para trocar filtro, grupos por categoria, melhor resultado no topo, prévia maior.
5. **Auditoria geral** do app e melhorar tudo (pode adicionar funções): menus de vidro no lugar dos nativos (ponytail em
   dock.rs/bar.rs), tooltips, consistência de espaçamento/fonte, bugs, RAM (Rust 160–310 MB vs C# 126 MB hoje: investigar).
6. Ao final: testes, release, prints no secundário, **deixar aberto no monitor principal** e relatório.

### Estado em 2026-12-18 ~noite
- Branch `rust-barra` (solo, push no origin). Último commit: `99060cc`.
- Rodando no principal: `rust\target\release\domglass.exe --tray-host` (modo normal: esconde a barra do Windows, tecla Win,
  settings reais `%APPDATA%\DomGlass\settings.json`, backup em `settings.backup-antes-rust-2026-12-18.json`). O DomGlass C#
  não está rodando. Para trocar o exe: `domglass.exe --exit`, compilar, abrir de novo com `--tray-host`.
- Worktree do agente Lucide: `.claude\worktrees\agent-aafd12f8e48038170` (branch `worktree-agent-aafd12f8e48038170`), parou
  no limite da API com o trabalho SEM commit: `lucide.rs`, `lucide_icons.rs`, `lucide_sheet.rs`, `rust/tools/`,
  `LICENSE-lucide` e 13 arquivos editados. Terminar, conferir a grade PNG, commitar e fazer merge.
- Módulos (rust/crates/domglass/src): main/app/ipc (ciclo de vida, instância única, --exit/--open/--selftest), bar+topbar
  (barra), draw (helpers de desenho do topo), ui (helpers do dock/busca: Win, TextBox, popup), dock (+fullscreen.rs: some com
  jogo em tela cheia), previews (miniaturas DWM), launcher/search/fileindex (busca + índice), launchpad, settings/
  settings_win, winkey (hook Win), tray (host da bandeja, `--tray-host`), control/sys/media (central), notif, panel, actions,
  winlist, logic (lógica pura + testes). 99 testes.
- Compilar: `%TEMP%\dg-cargo.cmd build --release -p domglass` (vcvars + cargo). Testes: `... test -p domglass`.
- Testar SEMPRE no secundário (836,-1080 1920x1080): `--monitor 1500,-500 --seconds N [--dock-shown] [--no-index]` com
  `DOMGLASS_CONFIG_DIR=%TEMP%\dg-smoke-cfg`; fundo de teste `%TEMP%\fundo.ps1` (print do WacOS). Precisa fechar a instância
  do principal antes (mutex), e reabrir depois. Nunca mouse/teclado simulado.
- Regras: respostas em português; commits com `Co-Authored-By`; agentes Sonnet em worktree isolado (o usuário pediu Sonnet).

## Passagem (2026-12-18, tarde) — o que a noite entregou
Branch `rust-barra`, tudo com push. 146 testes. Pedidos 1 a 5 da lista acima foram feitos; o que não deu para testar
sem mouse está marcado.

**Animação (anim.rs, pop.rs)**
- `anim.rs`: mola (Euler semi-implícito em passos de 1/480 s, independente da taxa do monitor), `Clock`, relógio de
  quadros no vsync (thread com `DwmFlush` posta `WM_FRAME` = WM_APP+0x2F0). `frames_on_for(hwnd, id)` / `frames_off_for`
  por dono. Ids em uso: 0 dock/gênio, 1 pop, 2 pílula da busca, 3 destaque do menu, 4 rolagem (busca/Launchpad),
  5 transições dos painéis.
- `pop.rs`: abrir/fechar de toda janela de vidro (forma do vidro + escala/opacidade do visual DComp numa mola).
  Estilos: PANEL_RIGHT, PANEL_CENTER_TOP, SEARCH, LAUNCHPAD, DIALOG, PREVIEW, TIP.
- Dock: sobe/desce em mola, ícone cresce e levanta sob o ponteiro (falloff), aperto, pulo ao abrir app (parábolas),
  rótulo com o nome (tip.rs). Gênio (genie.rs): minimizar pelo dock afunila a janela até o ícone e o restaurar volta.
  `--open genie` faz a demonstração no 1º app do monitor do dock.
- Painéis: `draw::Tweens` (hover que acende/apaga, interruptor que desliza, disco dos atalhos); rolagem no vsync;
  bordas da rolagem esmaecem (`ui::Canvas::fade_clip`).

**Telas novas ou refeitas**
- Busca estilo Spotlight: filtros Tudo/Apps/Arquivos/Pastas/Documentos/Imagens/Configurações (Tab, Ctrl+1..7,
  clique), 34 páginas das Configurações do Windows, prévia grande de imagem.
- Explorer "Arquivos" (explorer.rs, agente Opus): lateral, trilha, lista/ícones com miniatura, Quick Look no espaço,
  renomear/lixeira/copiar/colar/nova pasta, menu de vidro. `--open explorer`; dock ≡ "Arquivos"; "Abrir local" da busca.
  Debug: `DOMGLASS_EXPLORER_DEMO=<pasta>|grid|ql|slide|menu`.
- Menus de vidro (menu.rs) no lugar de todos os Win32 (barra, dock, energia, explorer); `Rótulo\tAtalho`. `--open menu`.
- Painel de controle: atalhos estilo macOS (ícone num disco), CPU/memória em 250 ms; notificação sem logo ganha sino.

**Correções**
- Reflexo do dock vazava um pincel por quadro (ManuallyDrop do `opacityBrush`).
- Comando de IPC com o menu de vidro aberto: o menu fecha e o comando segue (antes a instância travava).

**Não testado ao vivo (precisa de mouse)**: hover/aperto/pulo do dock, rótulo do dock, clique nos filtros, hover dos
painéis e do explorer, arrastar/redimensionar o explorer, renomear/lixeira/copiar de verdade.

**Testes de instância**: `DOMGLASS_INSTANCE=<nome>` separa mutex/eventos (nunca `--exit` sem ele: fecharia a do
Eduardo). Prints: `%TEMP%\burst.py prefixo n intervalo_ms l t r b` (BitBlt).

**Pendências / ideias**: gênio também quando minimiza pela barra de título (precisa de hook e de desligar a animação do
DWM só para a janela); RAM ~150 MB privados na partida (driver D3D + ícones; não vaza ao abrir/fechar, medido);
host da bandeja ainda não repassa ícones; pasta do explorer não se atualiza sozinha (recarrega ao focar).
