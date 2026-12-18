# Plano: DomGlass em Rust

Documento de passagem para outro agente. Leia também `HANDOFF.md` (estado do app em C#) e `README.md`.

## Por que

O DomGlass em C#/WPF gasta entre 290 e 380 MB de RAM privada e a barra e o dock levam ~1,9 s para aparecer
(medido em 2026-12-18, `%LOCALAPPDATA%\DomGlass\inicio.log`). O heap gerenciado é só ~6 MB. O resto é o WPF
(motor de desenho, uma superfície de vídeo por janela, em dois monitores, um ultrawide), o runtime .NET e
dados nativos: índice de apps ~37 MB, ícones ~23 MB, painéis pré-abertos ~15 MB.
O Eduardo também quer fluidez de celular 120 Hz, e o WPF limita isso.

## Metas (medíveis, conferir no mesmo PC)

| Métrica | Hoje (C#) | Meta (Rust) | Como medir |
|---|---|---|---|
| RAM privada 5 min após o logon | 290–380 MB | < 100 MB | linha "RAM aos 5 min" do `inicio.log` |
| Barra e dock na tela após o processo iniciar | ~1,9 s | < 0,5 s | linha "barra e dock prontos em" |
| Animações (abrir search, dock, launchpad) | limitado pelo WPF | na taxa do monitor (120/144 Hz) | PresentMon ou contador de quadros interno |
| Search: tecla até o resultado | medir na fase 0 | ≤ ao C# | log interno com tempo |

Os números da meta são estimativa (uma janela Win32 com Direct2D fica em 5–15 MB). **Fase 0 mede antes de
reescrever.** Se enxugar o C# chegar perto da meta, o Eduardo decide se a reescrita ainda vale.

## Fase 0: medir o C# (1 dia, decide se segue)

1. Medir RAM por parte: subir o C# com cada peça desligada por vez (sem painéis pré-abertos, sem índice de
   apps, sem ícones, só uma janela) e anotar a RAM privada. Ferramenta: VMMap (Sysinternals) ou
   `Get-Process DomGlass | % PrivateMemorySize64`.
2. Testar os cortes baratos no próprio C#: não pré-abrir painéis, destruir janelas escondidas, ícones sob
   demanda, ReadyToRun. Anotar o ganho de cada um.
3. Entregar uma tabela "peça → MB" ao Eduardo. Ele decide: enxugar o C# ou seguir para a Fase 1.

## Bases escolhidas pelo Eduardo (2026-12-18)

- **Explorador de arquivos do DomGlass = fork do rustyfiles** (github.com/gelenmedya/rustyfiles, MIT, Rust,
  ~14,5 mil estrelas, ativo). Ele já é um substituto do Explorer: abas, dois painéis, arquivos compactados como
  pasta, pré-visualização. Interface em GPUI (fork `rf-gpui` deles), workspace com crates `rf-*`.
  Manter o `LICENSE` e o aviso de copyright deles em tudo o que vier de lá.
- **Vidro = `crates/rf-glass` do rustyfiles (MIT).** Crate isolada, sem depender do resto. Vidro líquido por shader
  (`glass.hlsl`): captura a tela atrás da janela, desfoca e refrata, e o DirectComposition mostra atrás da cena do GPUI.
  Tem ajuste de frost, tint, refração e saturação (`LookParams`) e versão para peças pequenas, como a ilha do dock (`Look::sized`).
  O mesmo vidro serve para barra, dock, search e explorador, e o visual fica igual em tudo.
- **WacOS (github.com/renzyxreal/WacOS) NÃO pode ser usado como fonte.** A licença dele ("Source-Available") proíbe
  copiar ou adaptar qualquer parte (código, shaders, algoritmos, assets) em outro projeto sem permissão escrita do
  autor, e o DomGlass é público, com licença MIT. Não leia o código dele para reescrever. Os GIFs de
  `docs/screenshots/liquid-glass-*.gif` podem servir só como referência visual do resultado. Se o Eduardo quiser
  algo específico de lá, ele tem de pedir permissão escrita ao autor antes.
- **Custo do vidro a medir:** o `rf-glass` captura a tela (Windows.Graphics.Capture ou Desktop Duplication) e
  roda um shader. Medir RAM e GPU com barra + dock nos dois monitores (um ultrawide) contra a meta de < 100 MB.
  Se estourar, a saída é o backdrop do DWM (acrílico) nas peças que ficam sempre na tela, deixando o vidro líquido para os painéis.

## Arquitetura proposta

- **Linguagem e base:** Rust estável, crate `windows` (windows-rs) para Win32, COM e WinRT.
- **Interface:** GPUI, a mesma pilha do rustyfiles (fork `rf-gpui` + `gpui-kit`), para o shell e o explorador
  dividirem componentes, tema e vidro. GPUI desenha na GPU e acompanha a taxa do monitor.
  - No spike da Fase 1, confirmar que dá para fazer com GPUI: janela sem foco (`WS_EX_NOACTIVATE`), sempre no topo,
    fora da barra de tarefas, AppBar reservando espaço (barra de cima) e DPI por monitor. Se algo não fechar,
    a janela daquela peça vira Win32 direto (windows-rs) com o `rf-glass` por baixo.
- **Vidro:** `rf-glass` (ver Bases escolhidas).
- **Layout no repo:** pasta `rust/` com workspace Cargo, uma crate por área (regra "services-first" do
  Eduardo; duas sessões podem trabalhar em crates diferentes sem colidir):

```
rust/
  Cargo.toml            (workspace)
  crates/
    shell/              processo principal: instância única, IPC (--exit, --open), log de início, monitores
    ui/                 janela base: vidro, DPI por monitor, texto, ícones, animação (DComp/D2D/DWrite)
    bar/                barra de cima: relógio, mídia, sistema, bandeja
    dock/               dock: grupos, ordem salva, arrastar, miniaturas DWM
    tray/               hospedar a área de notificação (a parte mais difícil, ver Riscos)
    search/             launcher + índice de apps + índice de arquivos + calculadora
    launchpad/
    control-center/     som, brilho, wifi, bluetooth, energia
    notifications/
    settings/           settings.json (formato compatível com o C#) e janela de configurações
    explorer/           fork do rustyfiles (ou submódulo), com o tema e o vidro do DomGlass
```

Decisão a tomar na Fase 1 e registrar aqui: o explorador entra no mesmo workspace (as crates `rf-*` copiadas para
`rust/crates/`, com o crédito) ou continua como repo fork próprio, consumido por git. O fork separado facilita puxar
atualizações do rustyfiles; o mesmo workspace facilita dividir componentes.

## Mapa C# → Rust (o que cada arquivo faz hoje)

| C# (`src/`) | Linhas | Vai para | Observação |
|---|---|---|---|
| App.cs | 604 | shell | Main, `--selftest`, `--exit`, `--open <painel>`, `--startup`, mutex, log de início, esconder a barra do Windows |
| Native.cs, ShellWindow.cs | 106 + 323 | ui | P/Invokes, vidro, janela-base, menu padrão |
| TopBar.cs, SystemControls.cs | 187 + 197 | bar | relógio, mídia (`Windows.Media.Control`), energia |
| Tray.cs | 276 | tray | hoje usa ManagedShell; ordem fixa, arrastar para dentro/fora da seta |
| Dock.cs, Previews.cs, WindowList.cs | 317 + 203 + 88 | dock | janelas abertas, miniaturas `DwmRegisterThumbnail` |
| Launcher.cs, Search.cs, FileIndex.cs | 481 + 298 + 452 | search | duas colunas, ações, índice de arquivos próprio |
| Launchpad.cs | 144 | launchpad | |
| ControlCenter.cs | 500 | control-center | `Windows.Devices.Radios`, `Windows.Networking.Connectivity`, áudio, brilho (dxva2) |
| Notifications.cs | 203 | notifications | `Windows.UI.Notifications.Management` |
| Settings.cs, SettingsWindow.cs | 75 + 244 | settings | formato do `settings.json` igual, para migrar sem perder nada |
| WinKey.cs | 65 | shell | hook de teclado: tecla Win sozinha abre o search |

Total: ~4.800 linhas de C#. O comportamento de cada tela está no `HANDOFF.md` e nos prints do histórico.

## Fases

Cada fase termina com o critério de aceite cumprido e o C# ainda funcionando. O C# só sai quando o Rust
tiver paridade e o Eduardo aprovar.

1. **Spike (2–3 dias):** compilar o rustyfiles do jeito que está e medir RAM e tempo de abertura. Depois, uma barra
   no topo em GPUI com `rf-glass`, texto, relógio e uma animação de abrir/fechar.
   Aceite: barra com vidro < 40 MB, aparece em < 300 ms, animação na taxa do monitor, DPI certo nos dois monitores.
2. **Shell + barra + dock (sem bandeja):** instância única, `--exit`, `--open`, esconder/restaurar a barra
   do Windows (sempre restaurar ao sair ou travar), dock com ordem salva, arrastar e miniaturas.
3. **Search + launchpad:** índice de apps, índice de arquivos (portar `FileIndex.cs` e o formato de
   `files.idx`), calculadora, ações. Aceite: resultados iguais ao C# para o mesmo texto.
4. **Bandeja:** hospedar a área de notificação, ícones, cliques repassados, ordem fixa, seta.
   Aceite: Discord, Bitdefender, Steam e Gerenciador de Tarefas aparecem e respondem a clique.
5. **Central de controle + notificações + configurações.**
5b. **Explorador:** rustyfiles com o tema e o vidro do DomGlass, aberto pelo dock, pelo search ("Abrir local") e
   pelo Win+E se o Eduardo quiser. Aceite: abrir pasta, copiar/colar, arrastar para o dock e pré-visualização funcionando.
6. **Troca:** início com o Windows apontando para o exe Rust, comparação de métricas com a tabela das
   Metas, e o C# fica arquivado.

## Riscos

- **Bandeja (alto):** não existe ManagedShell em Rust. Referência: o código do ManagedShell
  (github.com/cairoshell/ManagedShell, `src/ManagedShell.WindowsTray/`: `TrayService.cs`,
  `NotificationArea.cs`, `ExplorerTrayService.cs`; confira a licença antes de portar trechos).
  Armadilhas já conhecidas:
  - Apps escondem ícones (NIS_HIDDEN) em vez de apagar. O Gerenciador de Tarefas cria um ícone novo por segundo.
  - A chave estável do ícone é o GUID ou o exe, nunca a dica (tooltip).
  Ver o commit `cb00bc4`.
- **Texto e layout:** sem WPF não há layout pronto. Rolagem, recorte de texto com "…", foco de teclado e
  menus de contexto precisam ser feitos ou vir do Slint.
- **Fontes de ícone:** Segoe Fluent Icons via DirectWrite. Atenção para não misturar glifo e texto numa
  fonte só (deu quadradinhos no C#).
- **Áudio, Wi-Fi e Bluetooth:** APIs WinRT pelo windows-rs funcionam, mas são assíncronas. Teste cada uma
  no spike da fase 5.

## Regras do Eduardo que valem para este trabalho

- Respostas em português, diretas.
- **Nunca mexer no mouse nem simular clique ou tecla nos testes.** Ele usa o PC enquanto você testa. Toda tela
  precisa abrir por comando (`domglass --open search|launchpad|control|notifications|tray|previews|menu`)
  e o teste é só print (`CopyFromScreen` ou equivalente).
- `--selftest` com as regras puras (ordem do dock, chaves da bandeja, calculadora, índice) desde a fase 2,
  rodando em menos de 2 s.
- Repo em modo solo (`git config claude.mode solo`): branch por tarefa, merge ff na main e push, sem PR.
- Antes de compilar, fechar a instância rodando (`--exit`), senão o exe fica travado.
- Nada de rodar como admin: o Eduardo cancelou essa ideia.

## Primeiro passo do próximo agente

Fase 0: medir no C# quanto cada peça custa de RAM e quanto os cortes baratos ganham, e mostrar a tabela ao
Eduardo antes de escrever uma linha de Rust.
