# DomGlass

Barra no topo, dock, busca, Launchpad, central de controle e notificações em vidro para Windows 11, pensados para vários monitores.

- **Barra no topo:** menu ≡ (pesquisar, Launchpad, configurações, sair), título da janela ativa, ícones dos apps em segundo plano: cada um fica na barra ou guardado dentro da seta, e você escolhe arrastando para dentro (até a seta ou o painel dela) ou para fora (até a barra); ordem fixa, tudo salvo, música tocando, bateria, som e rede (abre a central) e relógio com notificações.
- **Dock embaixo:** fixados da barra de tarefas do Windows, apps abertos nos monitores e o Launchpad no fim. Clicar foca, minimiza ou alterna entre as janelas do app. Parar o mouse sobre um app aberto mostra a miniatura ao vivo de cada janela (clicar abre, ✕ fecha). Os ícones ficam no lugar ao trocar de janela; arraste um ícone para o lado para mudar a ordem (fica salva e vale nos dois monitores). O botão direito fixa, desafixa, abre nova janela ou fecha.
- **Busca no lugar do Iniciar:** a tecla Windows sozinha abre (Win+qualquer tecla continua do Windows; Ctrl+Esc abre o Iniciar). Sem texto, mostra os fixados e todos os apps. Com texto, mostra apps, arquivos, pastas e o resultado de contas (`12*3+4`). Lista à esquerda e, à direita, os detalhes do item com as ações: Enter abre, Ctrl+Shift+Enter executa como administrador, Ctrl+Shift+E (ou Ctrl+Enter) abre o local do arquivo, Ctrl+Shift+C copia o caminho, Esc fecha. No topo, atalhos para o Launchpad, o menu de energia e as configurações. Arrasta pela alça, redimensiona pelas bordas e tem zoom (Ctrl+roda, Ctrl +/-), com tamanho e zoom guardados por monitor.
- **Arquivos com índice próprio:** o DomGlass indexa os nomes de todos os discos fixos (sem pastas de sistema, ocultas, de programas e de build), em cerca de 20 MB de memória, sem processo extra e sem admin. Arquivos novos, renomeados ou apagados entram na busca em segundos. O índice fica salvo em `%LOCALAPPDATA%\DomGlass\files.idx`, então a busca funciona logo depois do boot; até a primeira varredura terminar, usa o índice do Windows Search.
- **Central de controle** (som e rede na barra): rede cabeada ou Wi-Fi, Bluetooth, som, brilho do monitor via DDC/CI, modo escuro, manter acordado, modo avião, mudo, mídia tocando, uso de processador, memória e GPU, e energia.
- **Notificações:** as do Windows, com relógio grande, dispensar e limpar tudo.
- **Launchpad:** grade com todos os apps, busca e rolagem suave.
- **Dock que se esconde sozinho:** aparece quando o mouse encosta na borda de baixo; as janelas maximizadas usam a tela inteira.
- **Por monitor:** escolha na tela de configurações em quais monitores aparecem a barra e o dock.
- A barra de tarefas do Windows fica escondida enquanto o DomGlass roda e volta ao sair.
- Vidro fosco (desfoque do que está atrás, brilho e borda clara), cantos arredondados, intensidade e cor de destaque configuráveis.

## Requisitos

- Windows 11
- [.NET 8 SDK](https://dotnet.microsoft.com/download/dotnet/8.0) para compilar

## Compilar e rodar

```powershell
dotnet build -c Release
.\bin\Release\net8.0-windows10.0.19041.0\DomGlass.exe
```

| Comando | O que faz |
|---|---|
| `DomGlass.exe` | Inicia (só uma instância) |
| `DomGlass.exe --exit` | Fecha a instância que está rodando e devolve a barra de tarefas |
| `DomGlass.exe --open search` | Abre um painel na instância em execução (`search`, `launchpad`, `control`, `notifications`, `tray`, `previews`) |
| `DomGlass.exe --startup on` / `off` | Liga ou desliga o iniciar com o Windows (chave de inicialização do usuário, sem pedir admin). Pela tela de configurações, também cria a tarefa de logon que abre antes dos outros apps (pede UAC uma vez) |
| `DomGlass.exe --selftest` | Testa a lógica de agrupamento do dock, a escolha de monitores e a busca do índice de arquivos (código de saída 0 = ok) |
| `DomGlass.exe --indexbench <busca>` | Varre os discos e mostra entradas, tempo de varredura, memória do índice, tempo da busca e os 10 primeiros resultados |

As configurações ficam em `%APPDATA%\DomGlass\settings.json`.

## Limitações conhecidas

- Apps da Store (UWP) aparecem todos como `ApplicationFrameHost` no dock.
- A lista de janelas é atualizada a cada 1 s (por polling, não por eventos).
- Se o DomGlass for encerrado à força (Gerenciador de Tarefas), a barra do Windows pode continuar escondida. Rode `DomGlass.exe` e saia pelas configurações, ou reinicie o Explorer.

## Licença

MIT
