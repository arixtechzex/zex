# Editors

`vscode/` is the extension for Visual Studio Code, version 0.3.0: highlighting, snippets, and a client for the language
server. Its automated tests pass with the packaged `zex`; nobody has recorded trying it by hand yet.

Other editors can start the language server themselves: `zex lsp` speaks the Language Server Protocol 3.17 on stdin and
stdout, and `zex` has to be on the `PATH`. Neovim, Helix and Zed are untested.

The server reads the open directory and the packages that earlier builds fetched. It doesn't build or start anything
and doesn't use the network, so opening someone else's directory is safe. It never writes into the project. For a
project with dependencies it creates the directories of `$ZEX_HOME` that are missing, and with `vendor = true` it writes
`$ZEX_HOME/seen/<hash of the path>` for each package in `vendor/`: a hash recording that its files were compared with
`zex.lock`.

Projects that need a file of more than 4 MiB aren't checked. Documentation above declarations is shown without images,
HTML, or links other than `http` and `https`.

Formatting is what `zex fmt` does, whatever the editor's tab settings say.
