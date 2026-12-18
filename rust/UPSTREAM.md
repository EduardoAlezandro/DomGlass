# De onde vem o código de `rust/`

- `crates/domglass`: código do DomGlass, porte do app C# (`../src`). Não é fork de ninguém.
- `crates/rf-glass`: cópia do vidro do [rustyfiles](https://github.com/gelenmedya/rustyfiles) (MIT, Copyright (c) 2026
  Özer Güzel / gelenmedya), commit `a780ffc` de 2026-12-18, sem alteração. Licença em `LICENSE-rustyfiles`.

- `crates/domglass/src/lucide_icons.rs`: gerado por `tools/lucide-gen.py` a partir dos SVGs do [Lucide](https://lucide.dev)
  (ISC, Copyright (c) Lucide Contributors e Cole Bemis), pacote `lucide-static` 1.94.0, só os ícones usados. Licença em
  `LICENSE-lucide`. Para atualizar ou acrescentar ícone: ajustar `NAMES`/`LUCIDE_VERSION` no script e rodar `--fetch`.

O resto do rustyfiles **não** está aqui. A cópia inteira, só para consulta, fica fora do repo, em `D:\Projetos\rustyfiles-ref`
(com o `target/` já compilado). O WacOS é só referência visual (prints e GIFs): a licença dele proíbe usar o código.

Para puxar correções do `rf-glass`: `diff -r` de `crates/rf-glass` contra um clone novo do rustyfiles, aplicar só o que
interessa e atualizar o commit acima.
