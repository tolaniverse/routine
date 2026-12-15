-- Neovim 0.11+. Without the `routine` command, colors still work.
if vim.lsp.enable and vim.fn.executable("routine") == 1 then
  vim.lsp.enable("routine")
end
