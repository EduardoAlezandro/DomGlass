# Vitral

Barra no topo e dock de vidro escuro para Windows 11, pensados para vários monitores.

- **Barra no topo:** menu Iniciar, título da janela ativa, data e hora, bateria, atalhos para Wi-Fi/som (Win+A), notificações (Win+N) e configurações.
- **Dock embaixo:** apps fixados e apps abertos **naquele monitor**. Clicar foca, minimiza ou alterna entre as janelas do app. O botão direito fixa, desafixa, abre nova janela ou fecha.
- **Por monitor:** escolha na tela de configurações em quais monitores aparecem a barra e o dock.
- A barra de tarefas do Windows fica escondida enquanto o Vitral roda e volta ao sair.
- Fundo acrylic escuro nativo do Windows 11, cantos arredondados e cor de destaque configurável.

## Requisitos

- Windows 11 22H2 ou mais novo (o efeito de vidro usa `DWMWA_SYSTEMBACKDROP_TYPE`)
- [.NET 8 SDK](https://dotnet.microsoft.com/download/dotnet/8.0) para compilar

## Compilar e rodar

```powershell
dotnet build -c Release
.\bin\Release\net8.0-windows\Vitral.exe
```

| Comando | O que faz |
|---|---|
| `Vitral.exe` | Inicia (só uma instância) |
| `Vitral.exe --exit` | Fecha a instância que está rodando e devolve a barra de tarefas |
| `Vitral.exe --selftest` | Testa a lógica de agrupamento do dock e a escolha de monitores (código de saída 0 = ok) |

As configurações ficam em `%APPDATA%\Vitral\settings.json`.

## Limitações conhecidas

- Apps da Store (UWP) aparecem todos como `ApplicationFrameHost` no dock.
- A lista de janelas é atualizada a cada 1 s (por polling, não por eventos).
- Se o Vitral for encerrado à força (Gerenciador de Tarefas), a barra do Windows pode continuar escondida. Rode `Vitral.exe` e saia pelas configurações, ou reinicie o Explorer.

## Licença

MIT
