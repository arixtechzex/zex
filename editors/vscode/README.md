# Zex for VS Code

Colours, snippets and suggestions for Zex (`.zex`), and what `zex lsp` knows:
completion, hover, signatures, go to definition, references, symbols, rename,
inlay hints, formatting, diagnostics.

It is for Zex as it is written with `fc`, `fix` and `var`, results after `:`,
`->` in `match`, and the types `[T]` and `{K: V}`, and needs a `zex` that knows
them. `fn`, `let` and `=>` are coloured as errors. `zex fmt --migrate` of Zex
0.1.0 rewrites files that have them; later versions don't have it.

## Install

In VS Code: Extensions → `…` → Install from VSIX…, and choose the file
`zex-<version>.vsix`. Or with the `code` command:

```sh
code --install-extension zex-<version>.vsix
```

## Settings

| Setting | Default | |
|---|---|---|
| `zex.path` | `zex` | The `zex` to start as the language server: a full path (`~/` works), or a name looked for on `PATH`. A relative path is refused. |

`zex.path` is a setting of the machine: put it in the user settings
(`Preferences: Open User Settings (JSON)`):

```json
"zex.path": "~/.cargo/bin/zex"
```

A folder that is opened cannot set it, and the extension does not read a value
that a workspace has. It never runs anything that a file of the folder names.

Commands: `Zex: Restart the Language Server`, `Zex: Show the Output of the
Language Server`.

## What there is

| | Without `zex`, or in a folder that is not trusted | With `zex lsp` |
|---|---|---|
| Colours (TextMate grammar) | yes | yes |
| Snippets: `main`, `fc`, `pfc`, `fcf`, `fce`, `lambda`, `type`, `choice`, `typewhere`, `view`, `interface`, `match`, `loop`, `loopin`, `loopwhile`, `if`, `ifelse`, `elseif`, `fix`, `fixelse`, `var`, `list`, `map`, `const`, `defer`, `test`, `import` | yes | yes |
| Keywords, built-in annotations after `@` | yes | yes |
| Built-in types and functions, modules of `std` after `import` | yes | from the server |
| Names, members after `.`, arguments | | yes |
| Hover, signature help, definition, references, document symbols, rename, inlay hints | | yes |
| Formatting (also on save: `editor.formatOnSave` is on for Zex) | | yes |
| Diagnostics | | yes |

`zex lsp` is started only in a trusted folder (it reads the packages of the
folder). If it is not found, one message says how to set `zex.path`. If it
stops, it is started again, at most 4 times in 3 minutes; then it is left
stopped until the restart command. A message from it that is not a correct
frame, or larger than 32 MiB, ends the connection and stops it. On close it gets
`shutdown` and `exit`, and is killed if it is still there after 3 seconds.

What `zex lsp` does not offer (code actions, semantic tokens, workspace
symbols…) the extension does not offer either. `zex.toml` gets no colours of its
own (use an extension for TOML); it is sent to `zex lsp`, which checks it.

## Licence

MIT, with an additional permission for programs built with Zex: see `LICENSE.txt`.
The extension sends nothing anywhere: it talks only to the `zex` on this machine.
