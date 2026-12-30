# Working on the extension

Plain JavaScript on the API of VS Code and the library of Node: no npm package,
no build step. This file, the tests and the tools are not in the package.

## Making the package

Needs only `/bin/sh`, `sed` and `/usr/bin/zip`:

```sh
editors/vscode/pack.sh            # writes editors/vscode/dist/zex-<version>.vsix
editors/vscode/pack.sh /some/dir  # or there
```

The same files give the same bytes: the order and the times in the `.vsix` are
fixed. `LICENSE` is a copy of the one at the top of the repository.

## Layout

| | |
|---|---|
| `extension.js` | starts and stops; trust; finding `zex` |
| `CHANGELOG.md` | what each version changed |
| `src/rpc.js` | JSON-RPC frames over stdio, with caps |
| `src/client.js` | the process, document sync (incremental, as the server asks), diagnostics, file watching, restarts |
| `src/features.js` | the providers of VS Code for the capabilities the server names |
| `src/convert.js` | LSP ↔ VS Code, checking every value from the server |
| `src/static.js` | suggestions without the server |
| `src/find.js` | which `zex` |
| `syntaxes/zex.tmLanguage.json` | the grammar (spec §1, compiler/zex_syntax/src/lexer.rs) |
| `snippets/zex.json` | the snippets |
| `data/stdlib.json` | the modules of `std`, made by `tools/gen-stdlib.js` from `lib/std` |
| `icons/` | the icon of `.zex` files (`zex-dark.svg`, `zex-light.svg`) and of the extension (`zex.png`, made by `tools/gen-icons.js` from `tools/zex-logo.svg`) |

## The icon

The logo is a green Z with a lightning bolt through it (`#3DDC84`) on a dark
rounded square (`#0D1117`). The icons of files are the Z alone, with a margin
round it, as the icons of other languages have (it is about two thirds of the
box). Files of the logo:

| | |
|---|---|
| `tools/zex-logo.svg` | the logo, 64×64; not in the package |
| `icons/zex-light.svg` | the icon of `.zex` files in a light theme: the Z in `#12A150`, darker to stand out on white |
| `icons/zex-dark.svg` | the icon of `.zex` files in a dark theme: the Z in `#3DDC84` |
| `icons/zex.png` | the icon of the extension, 128×128, transparent corners |

The two SVGs are the files of the logo as they were drawn, copied as they are.
`zex.png` is drawn from `tools/zex-logo.svg` by `tools/gen-icons.js`, with
nothing but Node itself. VS Code shows a language's file icon only with a file
icon theme that has no icon of its own for that language, such as the default
Seti theme.

To change the logo:

1. Put the new `zex-logo.svg` in `tools/` and the new `zex-light.svg` and
   `zex-dark.svg` in `icons/`. The script reads a logo that is one `<rect>` (the
   square, with `rx`) and one `<path>` of straight lines (`M L H V Z`). It
   refuses anything else, curves included, rather than drawing it wrong.
2. Run `node editors/vscode/tools/gen-icons.js` to write `icons/zex.png`.
3. Run the tests. The `package` suite checks:
   - `zex.png` has the pixels that the script draws now;
   - the SVGs contain only `svg`, `path`, `rect` and `g`, and share the logo's Z;
   - the Z of the file icons leaves a margin, and is at most 70 % of the box;
   - the PNG is 128×128 RGBA.

   Its checks of the colours, the outline and a few pixels name this logo, so
   change them along with it.
4. Raise `version` in `package.json`, say what changed at the top of
   `CHANGELOG.md`, and run `pack.sh`.

## Tests

```sh
node editors/vscode/test/run.js
```

No network, no npm, no window of VS Code. Suites:

- `grammar`: the grammar run by `vscode-textmate` and `vscode-oniguruma` loaded
  from the VS Code app (`ZEX_VSCODE_APP`, default `/Applications/Visual Studio
  Code.app`), against `test/grammar/cases.js` and the token snapshots of
  `test/grammar/samples` (`--update` writes them again).
- `package`: no npm, the files, `pack.sh` and the layout of the `.vsix`, which
  has no other file and nothing that names the machine or its user.
  `ZEX_REFERENCE_VSIX` may name a `.vsix` that `vsce` made; then the layout and
  the manifest are compared with it too.
- `rpc`, `client`: the client against servers that send bad frames, answer
  slowly, die, or do not stop (`test/servers/fake-server.js`), with a fake of the
  `vscode` module (`test/lib/fake-vscode.js`).
- `static`: suggestions without `zex`, finding `zex`, trust.
- `zex`: a real `zex lsp`, and every snippet through `zex check`, those with a
  condition also with it in parentheses. `ZEX_BIN` is the `zex` (default
  `target/debug/zex` of the repository); it must know `fc`. `ZEX_LSP_BIN` is the one
  whose `zex lsp` is joined, if it is another: a server of the spelling from
  before gets its programs in that, and without `zex lsp` those tests are
  skipped. `ZEX_LIM` may name a Perl script that runs `<seconds> <command…>`
  with caps on time and memory. `ZEX_HOME` is one of their own if it is not set.

`ZEX_TEST_TMP` says where temporary files go (default: the system's).

Not tried: the extension inside a window of VS Code.
