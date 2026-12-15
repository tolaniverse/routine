const { workspace } = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");

let client;

exports.activate = () => {
  const command = workspace.getConfiguration("routine").get("path");
  client = new LanguageClient(
    "routine",
    "Routine",
    { command, args: ["lsp"] },
    { documentSelector: [{ language: "routine" }] },
  );
  return client.start();
};

exports.deactivate = () => client?.stop();
