const fs = require("fs/promises");
const path = require("path");
const vscode = require("vscode");

const REQUEST_FILE = ".claude-visible-request.json";
const AUTO_SUBMIT_PREFIX = "__CODEX_AUTOSUBMIT__";

function activate(context) {
  const output = vscode.window.createOutputChannel("Claude Visible");
  let queue = Promise.resolve();

  const enabled = () =>
    vscode.workspace
      .getConfiguration("claudeVisible")
      .get("enabled", false);

  const enqueue = (uri) => {
    queue = queue
      .then(() => processRequest(context, output, uri, enabled))
      .catch((error) => {
        const message = error instanceof Error ? error.message : String(error);
        output.appendLine(`[error] ${message}`);
        void vscode.window.showErrorMessage(`Claude Visible: ${message}`);
      });
    return queue;
  };

  const processAll = () => {
    if (!enabled()) {
      return Promise.resolve();
    }

    const folders = vscode.workspace.workspaceFolders ?? [];
    return Promise.all(
      folders.map((folder) =>
        enqueue(vscode.Uri.file(path.join(folder.uri.fsPath, REQUEST_FILE))),
      ),
    );
  };

  context.subscriptions.push(output);
  context.subscriptions.push(
    vscode.commands.registerCommand(
      "claude-visible.processPendingRequest",
      processAll,
    ),
  );

  for (const folder of vscode.workspace.workspaceFolders ?? []) {
    const watcher = vscode.workspace.createFileSystemWatcher(
      new vscode.RelativePattern(folder, REQUEST_FILE),
    );
    watcher.onDidCreate(enqueue, undefined, context.subscriptions);
    watcher.onDidChange(enqueue, undefined, context.subscriptions);
    context.subscriptions.push(watcher);
  }

  setTimeout(() => void processAll(), 500);
}

async function processRequest(context, output, uri, enabled) {
  if (!enabled()) {
    return;
  }

  let raw;
  try {
    raw = await fs.readFile(uri.fsPath, "utf8");
  } catch (error) {
    if (error && error.code === "ENOENT") {
      return;
    }
    throw error;
  }

  const request = JSON.parse(raw.replace(/^\uFEFF/, ""));
  if (typeof request.id !== "string" || request.id.length === 0) {
    throw new Error(`${REQUEST_FILE} is missing a non-empty string id`);
  }
  if (typeof request.prompt !== "string" || request.prompt.trim().length === 0) {
    throw new Error(`${REQUEST_FILE} is missing a non-empty string prompt`);
  }

  const requestKey = `${uri.fsPath}:${request.id}`;
  if (context.workspaceState.get("lastRequestKey") === requestKey) {
    return;
  }

  await context.workspaceState.update("lastRequestKey", requestKey);
  output.appendLine(`[open] ${request.id}`);
  await vscode.commands.executeCommand(
    "claude-vscode.primaryEditor.open",
    typeof request.sessionId === "string" ? request.sessionId : undefined,
    AUTO_SUBMIT_PREFIX + request.prompt,
  );
}

function deactivate() {}

module.exports = { activate, deactivate };
