# DomGlass

Barra no topo e dock de vidro escuro para Windows 11, pensados para vários monitores.

- **Barra no topo:** menu Iniciar, título da janela ativa, data e hora, bateria, atalhos para Wi-Fi/som (Win+A), notificações (Win+N) e configurações.
- **Dock embaixo:** apps fixados e apps abertos **naquele monitor**. Clicar foca, minimiza ou alterna entre as janelas do app. O botão direito fixa, desafixa, abre nova janela ou fecha.
- **Busca no lugar do Iniciar:** a tecla Windows sozinha abre (Win+qualquer tecla continua do Windows; Ctrl+Esc abre o Iniciar). Sem texto, mostra os fixados e todos os apps. Com texto, mostra apps, arquivos, pastas e o resultado de contas (`12*3+4`). Enter abre, Ctrl+Enter mostra na pasta, Esc fecha.
- **Arquivos pelo [Everything](https://www.voidtools.com/):** se ele estiver instalado (`winget install voidtools.Everything voidtools.Everything.Cli`), a busca cobre todos os discos na hora. Sem ele, usa o índice do Windows Search.
- **Central de controle** (ícone de rede na barra): Wi-Fi ou rede cabeada, Bluetooth, modo escuro, volume com mudo, brilho do monitor via DDC/CI, mídia tocando (anterior, play/pausa e próxima), bloquear, suspender, reiniciar e desligar.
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
| `DomGlass.exe --selftest` | Testa a lógica de agrupamento do dock e a escolha de monitores (código de saída 0 = ok) |

As configurações ficam em `%APPDATA%\DomGlass\settings.json`.

## Limitações conhecidas

- Apps da Store (UWP) aparecem todos como `ApplicationFrameHost` no dock.
- A lista de janelas é atualizada a cada 1 s (por polling, não por eventos).
- Se o DomGlass for encerrado à força (Gerenciador de Tarefas), a barra do Windows pode continuar escondida. Rode `DomGlass.exe` e saia pelas configurações, ou reinicie o Explorer.

## Licença

MIT
