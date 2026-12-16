-- Neovim 0.11+. Without the `routine` command, colors still work.
if vim.lsp.enable and vim.fn.executable("routine") == 1 then
  vim.lsp.enable("routine")

  -- Tidy files on save, like `routine fmt`. A file with a syntax error is saved
  -- as it is. Turn it off with `vim.g.routine_format_on_save = false`.
  vim.api.nvim_create_autocmd("BufWritePre", {
    group = vim.api.nvim_create_augroup("routine_format", {}),
    pattern = "*.rn",
    callback = function(ev)
      if vim.g.routine_format_on_save == false then
        return
      end
      for _, client in ipairs(vim.lsp.get_clients({ bufnr = ev.buf, name = "routine" })) do
        if client:supports_method("textDocument/formatting") then
          vim.lsp.buf.format({ bufnr = ev.buf, id = client.id, timeout_ms = 1000 })
        end
      end
    end,
  })
end
