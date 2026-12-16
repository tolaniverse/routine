# Editor support

`routine lsp` is a language server: errors as you type (the compiler's own),
colors, hover docs, completion, go to definition and a file outline. It works
across files, also with changes you haven't saved yet.

First install the `routine` command:

```
cargo install routine-lang
```

The plugins below come from this repository, so you need a copy of it.

Files are tidied when you save them, as `routine fmt` does. To turn that off, use
`vim.g.routine_format_on_save = false` in Neovim, or
`"[routine]": { "editor.formatOnSave": false }` in VS Code.

## Neovim (0.11 or newer)

Add this to your `init.lua`, with the path to your copy of the repo. Spaces in
the path are fine in this form.

```lua
vim.opt.rtp:append("/path/to/routine/editors/nvim")
```

Open a `.rn` file. `:checkhealth vim.lsp` shows whether the server is running.
Colors work even without it. Handy built-in keys: `K` hover, `Ctrl-]` go to
definition, `Ctrl-x Ctrl-o` completion, `gO` outline.

## VS Code (and Cursor, Windsurf, ...)

Not on the marketplace yet. Build and install it:

```
cd editors/vscode
npm install
npx @vscode/vsce package --skip-license
code --install-extension routine-lang-0.0.1.vsix
```

If `routine` isn't on the PATH your editor sees, set `routine.path`.

## OpenCode

OpenCode V2 accepts an `lsp` setting but doesn't start language servers yet
(checked with 2.5.1). This plugin does the useful part: whenever the agent
edits a `.rn` file, it gets the compiler's errors back with the edit.

It's already on inside this repo (see `opencode.json`). For your other projects,
add it to `~/.config/opencode/opencode.json`, with the path to your copy:

```json
"plugins": ["/path/to/routine/editors/opencode"]
```

## Other editors

Point any LSP client at `routine lsp` (it talks over stdin and stdout) for
files ending in `.rn`. Colors come from semantic tokens, so they need an editor
that supports those. `vscode/syntaxes/routine.tmLanguage.json` is a TextMate
grammar that JetBrains IDEs and Sublime Text can also load.
