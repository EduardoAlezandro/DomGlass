# DomGlass: estado do projeto (handoff de 2026-12-18)

Shell para Windows 11 em C# WPF (.NET 8), projeto pessoal e público do Eduardo: https://github.com/EduardoAlezandro/DomGlass (MIT).
Nome em homenagem ao filho dele, Dominic. Antes se chamava Vitral; o GitHub redireciona o nome antigo.

## Rodar

```powershell
cd D:\Projetos\DomGlass
.\bin\Release\net8.0-windows10.0.19041.0\DomGlass.exe --exit   # fecha a instância e devolve a barra do Windows
dotnet build -c Release
.\bin\Release\net8.0-windows10.0.19041.0\DomGlass.exe --selftest   # 0 = ok
Start-Process .\bin\Release\net8.0-windows10.0.19041.0\DomGlass.exe
.\bin\Release\net8.0-windows10.0.19041.0\DomGlass.exe --open search   # search|launchpad|control|notifications|tray|previews
```

Configurações: `%APPDATA%\DomGlass\settings.json`.

## Regras de trabalho (pedidas pelo Eduardo)

- **Nunca mexer no mouse nem simular clique ou tecla nos testes.** Ele usa o PC enquanto o agente testa. Abrir painéis com
  `--open <painel>` e só tirar print (CopyFromScreen). Os popups abrem no monitor onde está o cursor dele.
  A animação de entrada leva cerca de 320 ms; esperar antes do print.
- Ele quer visual estilo iOS: vidro transparente, limpo, animações fluidas (sensação de 120 Hz). A central de controle é a
  referência de estilo que ele aprovou ("ficou bonita").
- Respostas em português. Commits com `git commit -F -` via heredoc no bash e a linha
  `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Não usar PowerShell 5.1 Get/Set-Content em arquivos UTF-8
  (corrompe acentos); editar com Python ou com as ferramentas de edição.

## Máquina dele

- AtlasOS (Windows 11, build 26300). Monitor principal 3440x1440 ultrawide em (0,0); segundo 1920x1080 em (836,-1080).
- Só cabo de rede; sem Wi-Fi e sem Bluetooth. Wallpaper Engine ativo. "Cor de destaque nas barras de título" ligada.
- O índice do Windows no AtlasOS é mínimo; por isso a busca de arquivos usa o índice próprio (FileIndex.cs).

## Arquivos (src/)

| Arquivo | O quê |
|---|---|
| App.cs | Main (`--selftest`, `--indexbench`, `--exit`, `--open`), tema XAML (estilos Glass, DockItem, ResultItem, slider, menus), Rebuild por monitor, Taskbar hide/restore, Display.MaxRefreshRate |
| ShellWindow.cs | Base das AppBars (barra e dock), `Surface()` (vidro com borda), GlassPopup (base dos painéis: ShowAt, AnimateIn, Dismiss, StayOnDeactivate, GlassTint), SmoothScroll |
| Native.cs | P/Invoke; `ApplyGlass(h, tint)` |
| TopBar.cs | Barra: menu ≡ (Pesquisar, Launchpad, Configurações, Sair), título da janela ativa, seta da bandeja, aba de música, bateria, aba som+rede (abre a central), sino+relógio (abre notificações) |
| Dock.cs | Dock que se esconde: fixados da barra de tarefas + apps abertos nos dois monitores, item Launchpad no fim, `Dock.Held` mantém visível |
| Previews.cs | Miniaturas ao vivo (DWM thumbnails) ao parar o mouse num app aberto do dock; nunca pega o foco |
| Launcher.cs | Search estilo Spotlight (tecla Win): seções, calculadora, arquivos, Ctrl+Enter mostra na pasta, arrastável pela alça, redimensionável, tamanho e zoom por monitor |
| Launchpad.cs | Grade de apps; até 1500 px de largura no ultrawide; rolagem suave; ícones grandes pré-carregados |
| ControlCenter.cs | Central de controle (Ethernet/Wi-Fi, Bluetooth, som com barra segmentada, brilho DDC/CI, atalhos, mídia, CPU/memória/GPU, energia) + SystemStats |
| Notifications.cs | Leitura das notificações do Windows (UserNotificationListener), painel com relógio grande, dispensar e "Limpar tudo" |
| Tray.cs | Bandeja via ManagedShell (NuGet): ícones dos apps em segundo plano, cliques repassados |
| Search.cs | Result, Pins (fixados da barra de tarefas), AppIndex (+ pré-carga de ícones, filtro IsApp), FileSearch (FileIndex; índice do Windows até a 1ª varredura), Calc, ShellIcons (Get 32 px, Large via IShellItemImageFactory) |
| FileIndex.cs | Índice próprio de arquivos: nomes num blob Latin-1, pai e data em `int[]`, salvo em `%LOCALAPPDATA%\DomGlass\files.idx`, varredura em thread de prioridade baixa a cada boot, FileSystemWatcher por disco fixo. ~585 mil entradas = ~19 MB, busca < 20 ms |
| SystemControls.cs | Volume (Core Audio), Brightness (DDC/CI), Wireless, Media, DarkMode, Power |
| Settings.cs / SettingsWindow.cs | Configurações (monitores da barra e do dock, cor de destaque, escurecer o vidro, fixados, SearchLayouts por monitor) |
| WinKey.cs | Hook de teclado: tecla Win sozinha abre o search |
| WindowList.cs | Janelas abertas (regras do alt-tab) e ícones de exe |

## Decisões e armadilhas já descobertas

- **Vidro:** o efeito antigo (`SetWindowCompositionAttribute`, ACCENT 3/4) vira **cor lisa em janela ativa** nesta build.
  O search usa o acrylic oficial (`DWMWA_SYSTEMBACKDROP_TYPE = 3`) quando `GlassTint = 0`, e isso funcionou (vidro de verdade).
  **A central, as notificações, a bandeja, o Launchpad e a barra ainda usam o efeito antigo.** Próximo passo provável:
  passar todos para o backdrop oficial e conferir por print.
- `DWMWA_CAPTION_COLOR = nenhuma` em todas as janelas: sem isso, o search redimensionável ganhava uma faixa marrom no topo
  (cor de destaque na barra de título).
- `Settings` serializa com System.Text.Json: propriedade que não vira JSON (Brush) precisa de `[JsonIgnore]`, senão Salvar
  derruba o app. O selftest cobre isso.
- O Salvar das configurações cria um `Settings` novo: campos que não estão na tela (SearchLayouts) precisam ser copiados de
  `App.Config` em SettingsWindow.
- A barra do Windows é achada por `Shell_TrayWnd` **de outro processo**, porque o ManagedShell cria uma no nosso.
- Animações: `Timeline.DesiredFrameRate` = maior taxa entre os monitores. Rolagem e dock seguem `CompositionTarget.Rendering`.
- O "Limpar tudo" do Windows (ClearNotifications) não faz nada em app sem pacote; removemos uma a uma.

## Pedidos em aberto / não confirmados por ele

- Confirmar: arrastar o search pela alça; faixa marrom sumiu; tamanho e zoom por monitor; aba som+rede; fluidez do
  Launchpad (no ultrawide ainda pode pesar).
- Vidro oficial nos outros painéis (ver acima).
- Não perturbe e Luz noturna ficaram de fora da central (sem API pública).
- Adiado desde o começo: mudar o visual do Explorer (Windhawk / ExplorerBlurMica).
