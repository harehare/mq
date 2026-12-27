import * as lc from "vscode-languageclient/node";
import * as vscode from "vscode";
import * as https from "https";
import * as fs from "fs";
import * as path from "path";
import which from "which";
import { MqDebugConfigurationProvider } from "./providers/debugger";
import { MqCodeLensProvider } from "./providers/codelens";
import { LspStatusBarManager } from "./providers/statusbar";
import { registerMqTestController } from "./providers/testController";

const MQ_VERSION_KEY = "mq.version" as const;
const QUERY_HISTORY_KEY = "mq.queryHistory" as const;
const QUERY_HISTORY_MAX_SIZE = 20;
const COMMANDS = ["mq/run"] as const;

const EXAMPLES = `# To hide these examples, set mq.showExamplesInNewFile to false in settings
# Extract js code
select(.code.lang == "js")

# Extract list
.[]

# Extract table
.[][]

# Extract MDX
select(is_mdx())

# Custom function
def snake_to_camel(x):
  let words = split(x, "_")
  | foreach (word, words):
    let first_char = upcase(first(word))
    | let rest_str = downcase(slice(word, 1, len(word)))
    | s"\${first_char}\${rest_str}";
  | join("");
| snake_to_camel()

# Markdown Toc
.h
| let text = to_text()
| let anchor = downcase(replace(text, " ", "-"))
| let link = to_link("#" + anchor, markdown_escape(text, "link_label"), "")
| let level = .h.depth
| if (!is_none(level)): to_md_list(link, level - 1)

# CSV parse
include "csv" | csv_parse("a,b,c\n1,2,3\n4,5,6", true) | csv_to_markdown_table()

# Extract Front Matter
import "yaml" | if (.yaml): yaml::yaml_parse() | get(:title)

# Sort by property
[{"name": "Bob", "age": 30}, {"name": "Alice", "age": 25}]
| sort_by(fn(x): get(x, "age");)

# Group by predicate
[1, 2, 3, 4, 5, 6, 7, 8]
| group_by(fn(x): if (x % 2 == 0): "even" else: "odd";)

# Sum with fold
fold([1, 2, 3, 4, 5], 0, fn(acc, x): acc + x;)

# Take from an infinite stream (values are computed lazily)
stream_range(1, None) | map(fn(x): x * x;) | take(5) | collect()

# Generator function with yield
def fib():
  var a = 0 | var b = 1
  | while (true):
      yield: a
      | let t = a + b
      | a = b
      | b = t
    end
end
| fib() | take_while(fn(x): x < 100;) | collect()

# Stop at the first matching node
nodes | to_coroutine() | filter(fn(n): is_code(n) && attr(n, "lang") == "rust";) | first()

# Read a large file lazily (run with --allow-read)
stream_lines("app.log") | filter(fn(line): contains(line, "ERROR");) | take(10) | collect()

# Pick specific dict fields
{"name": "mq", "version": "0.7.0", "internal_id": 42}
| pick(["name", "version"])

# Parse relative dates
date_relative(now(), "3 days ago") | strftime("%Y-%m-%d")

# Compare semantic versions
include "semver" | semver_gt(semver_parse("2.1.0"), semver_parse("2.0.5"))

# Stringify to TOML
include "toml" | {"title": "mq", "version": "0.7.0"} | toml_stringify()

# Uppercase all headings (run with the -U/--update flag to apply in place)
.h | upcase()
`;

let client: lc.LanguageClient | null = null;
let codeLensProvider: vscode.Disposable | null = null;
let statusBarManager: LspStatusBarManager | null = null;
let globalStorageBinPath: string | null = null;

const InputFormatMap = {
  md: "markdown",
  mdx: "mdx",
  html: "html",
  txt: "text",
} as const;
type InputFormatExtension = keyof typeof InputFormatMap;
type InputFormat = (typeof InputFormatMap)[keyof typeof InputFormatMap];

interface FilePickerItem {
  label: string;
  description: string;
  uri: vscode.Uri;
}

// Helper functions
function getInputFormatFromExtension(extension: string): InputFormat {
  const formatKey = (
    Object.keys(InputFormatMap) as Array<InputFormatExtension>
  ).includes(extension as InputFormatExtension)
    ? (extension as InputFormatExtension)
    : "md";
  return InputFormatMap[formatKey];
}

function createFilePickerItems(files: vscode.Uri[]): FilePickerItem[] {
  return files.map((uri) => {
    const relativePath = vscode.workspace.asRelativePath(uri);
    const fileName = uri.fsPath.split(/[/\\]/).pop() || relativePath;
    return {
      label: fileName,
      description: relativePath,
      uri,
    };
  });
}

async function selectMarkdownFile(): Promise<{
  document: vscode.TextDocument;
  inputFormat: InputFormat;
} | null> {
  const mdFiles = await vscode.workspace.findFiles(
    "**/*.{md,mdx,html,csv,tsv,txt}",
  );

  if (mdFiles.length === 0) {
    vscode.window.showInformationMessage(
      "No .md, .mdx, .html, .csv, .tsv, or .txt files found in workspace",
    );
    return null;
  }

  const items = createFilePickerItems(mdFiles);
  const selectedItem = await vscode.window.showQuickPick(items, {
    placeHolder: "Select a .md, .mdx, .html, .csv, .tsv or .txt file as input",
  });

  if (!selectedItem) {
    return null;
  }

  const document = await vscode.workspace.openTextDocument(selectedItem.uri);
  const extension = selectedItem.uri.fsPath.split(".").pop() || "";
  const inputFormat = getInputFormatFromExtension(extension);

  return { document, inputFormat };
}

function getQueryHistory(context: vscode.ExtensionContext): string[] {
  return context.globalState.get<string[]>(QUERY_HISTORY_KEY, []);
}

async function addQueryToHistory(
  context: vscode.ExtensionContext,
  query: string,
): Promise<void> {
  const history = [
    query,
    ...getQueryHistory(context).filter((q) => q !== query),
  ].slice(0, QUERY_HISTORY_MAX_SIZE);
  await context.globalState.update(QUERY_HISTORY_KEY, history);
}

async function promptForQuery(
  context: vscode.ExtensionContext,
): Promise<string | undefined> {
  const history = getQueryHistory(context);
  const toItems = (queries: string[]) =>
    queries.map((query) => ({ label: query }));

  const quickPick = vscode.window.createQuickPick();
  quickPick.placeholder = "Enter mq query to execute";
  quickPick.items = toItems(history);

  quickPick.onDidChangeValue((value) => {
    if (!value) {
      quickPick.items = toItems(history);
      return;
    }
    quickPick.items = [
      { label: value, description: "New query" },
      ...toItems(history.filter((query) => query !== value)),
    ];
  });

  return new Promise<string | undefined>((resolve) => {
    quickPick.onDidAccept(() => {
      const query = quickPick.selectedItems[0]?.label ?? quickPick.value;
      quickPick.hide();
      resolve(query || undefined);
    });
    quickPick.onDidHide(() => {
      quickPick.dispose();
      resolve(undefined);
    });
    quickPick.show();
  });
}

function getActiveEditorValidation(): vscode.TextEditor | null {
  const editor = vscode.window.activeTextEditor;
  if (!editor) {
    vscode.window.showErrorMessage("No active editor");
    return null;
  }
  return editor;
}

// Serves builtin.mq and the standard modules that go-to-definition opens as `mq-std:` documents.
function registerVirtualDocumentProvider(context: vscode.ExtensionContext) {
  context.subscriptions.push(
    vscode.workspace.registerTextDocumentContentProvider("mq-std", {
      async provideTextDocumentContent(uri: vscode.Uri) {
        if (!client) {
          return undefined;
        }
        const text = await client.sendRequest<string | null>(
          "mq/virtualDocument",
          { uri: uri.toString() },
        );
        return text ?? undefined;
      },
    }),
  );
}

// Command registration functions
function registerNewCommand(context: vscode.ExtensionContext) {
  context.subscriptions.push(
    vscode.commands.registerCommand("mq.new", async () => {
      const config = vscode.workspace.getConfiguration("mq");
      const showExamplesInNewFile = config.get<boolean>(
        "showExamplesInNewFile",
      );
      const document = await vscode.workspace.openTextDocument({
        language: "mq",
        content: showExamplesInNewFile ? EXAMPLES : "",
      });
      await vscode.window.showTextDocument(document);
    }),
  );
}

function registerLspCommands(context: vscode.ExtensionContext) {
  context.subscriptions.push(
    vscode.commands.registerCommand("mq.installServers", async () => {
      await stopLspServer();
      const installedPath = await installServers(context, true);
      await startLspServer(installedPath ?? undefined);
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.stopLSPServer", async () => {
      await stopLspServer();
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.restartLSPServer", async () => {
      await stopLspServer();
      await startLspServer();
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.showLspStatus", async () => {
      if (statusBarManager) {
        await statusBarManager.showStatusMenu();
      }
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.showLSPOutput", () => {
      if (client) {
        client.outputChannel?.show();
      }
    }),
  );
}

function registerDebugCommands(context: vscode.ExtensionContext) {
  const provider = new MqDebugConfigurationProvider(context);
  context.subscriptions.push(
    vscode.debug.registerDebugConfigurationProvider("mq", provider),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.debugCurrentFile", async () => {
      const editor = vscode.window.activeTextEditor;
      if (!editor) {
        vscode.window.showErrorMessage("No active editor");
        return;
      }

      if (editor.document.languageId !== "mq") {
        vscode.window.showErrorMessage("Active file is not a .mq file");
        return;
      }

      if (editor.document.isDirty) {
        await editor.document.save();
      }

      const selectedFile = await selectMarkdownFile();
      if (!selectedFile) {
        return;
      }

      const config: vscode.DebugConfiguration = {
        type: "mq",
        name: "Debug Current File",
        request: "launch",
        queryFile: editor.document.uri.fsPath,
        inputFile: selectedFile.document.uri.fsPath,
      };

      const success = await vscode.debug.startDebugging(undefined, config);
      if (!success) {
        vscode.window.showErrorMessage(
          "Failed to start debugging. Please ensure mq-dbg is installed and the configuration is correct.",
        );
      }
    }),
  );
}

function registerMqExecutionCommands(context: vscode.ExtensionContext) {
  context.subscriptions.push(
    vscode.commands.registerCommand("mq.runSelectedText", async () => {
      const command = selectedText();
      if (!command) {
        return;
      }

      const selectedFile = await selectMarkdownFile();
      if (!selectedFile) {
        return;
      }

      return await executeCommand(
        "mq/run",
        command,
        selectedFile.document.getText(),
        selectedFile.inputFormat,
      );
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.executeMqQuery", async () => {
      const editor = getActiveEditorValidation();
      if (!editor) {
        return;
      }

      const query = await promptForQuery(context);

      if (!query) {
        vscode.window.showErrorMessage("No query entered");
        return;
      }

      await addQueryToHistory(context, query);

      const extension = editor.document.uri.fsPath.split(".").pop() || "";
      const inputFormat = getInputFormatFromExtension(extension);

      await executeCommand(
        "mq/run",
        query,
        editor.document.getText(),
        inputFormat,
      );
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("mq.executeMqFile", async () => {
      const editor = getActiveEditorValidation();
      if (!editor) {
        return;
      }

      const mqFiles = await vscode.workspace.findFiles("**/*.mq");
      if (mqFiles.length === 0) {
        vscode.window.showInformationMessage("No .mq files found in workspace");
        return;
      }

      const items = createFilePickerItems(mqFiles);
      const selectedItem = await vscode.window.showQuickPick(items, {
        placeHolder: "Select a .mq file to execute",
      });

      if (!selectedItem) {
        await vscode.window.showInformationMessage("No file selected");
        return;
      }

      const document = await vscode.workspace.openTextDocument(
        selectedItem.uri,
      );
      const extension = editor.document.uri.fsPath.split(".").pop() || "";
      const inputFormat = getInputFormatFromExtension(extension);

      await executeCommand(
        "mq/run",
        document.getText(),
        editor.document.getText(),
        inputFormat,
      );
    }),
  );

  context.subscriptions.push(
    vscode.commands.registerCommand(
      "mq.runQueryAndShowInEditor",
      async (query: string) => {
        const selectedFile = await selectMarkdownFile();
        if (!selectedFile) {
          return;
        }

        return await executeCommand(
          "mq/run",
          query,
          selectedFile.document.getText(),
          selectedFile.inputFormat,
        );
      },
    ),
  );

  // Initialize Code Lens provider
  updateCodeLensProvider(context);

  // Watch for configuration changes
  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration("mq.enableCodeLens")) {
        updateCodeLensProvider(context);
      }
    }),
  );
}

function updateCodeLensProvider(context: vscode.ExtensionContext) {
  const config = vscode.workspace.getConfiguration("mq");
  const enableCodeLens = config.get<boolean>("enableCodeLens", true);

  // Dispose existing provider if it exists
  if (codeLensProvider) {
    codeLensProvider.dispose();
    codeLensProvider = null;
  }

  // Register new provider if enabled
  if (enableCodeLens) {
    codeLensProvider = vscode.languages.registerCodeLensProvider(
      { language: "mq" },
      new MqCodeLensProvider(),
    );
    context.subscriptions.push(codeLensProvider);
  }
}

async function promptUpdateAndStartFromStorage(
  context: vscode.ExtensionContext,
  storageLspPath: string,
) {
  const prevVersion = context.globalState.get<string>(MQ_VERSION_KEY);
  const currentVersion = context.extension.packageJSON.version;

  if (!prevVersion || currentVersion === prevVersion) {
    await startLspServer(storageLspPath);
    return;
  }

  const selected = await vscode.window.showInformationMessage(
    "mq has been updated. Would you like to download the latest version?",
    "Yes",
    "No",
  );

  if (selected === "Yes") {
    const newPath = await downloadFromRelease(context, true);
    await startLspServer(newPath ?? storageLspPath);
  } else {
    await context.globalState.update(MQ_VERSION_KEY, currentVersion);
    await startLspServer(storageLspPath);
  }
}

async function promptUpdateAndStartFromPath(context: vscode.ExtensionContext) {
  const prevVersion = context.globalState.get<string>(MQ_VERSION_KEY);
  const currentVersion = context.extension.packageJSON.version;

  if (prevVersion && currentVersion === prevVersion) {
    await startLspServer();
    return;
  }

  const selected = await vscode.window.showInformationMessage(
    "mq has been updated. Would you like to install the latest version?",
    "Yes",
    "No",
  );

  if (selected === "Yes") {
    await installServers(context, false);
  } else {
    await context.globalState.update(MQ_VERSION_KEY, currentVersion);
  }

  await startLspServer();
}

async function promptInstallAndStart(context: vscode.ExtensionContext) {
  const selected = await vscode.window.showInformationMessage(
    "Install mq?",
    "Yes",
    "No",
  );

  if (selected === "Yes") {
    const installedPath = await installServers(context, false);
    await startLspServer(installedPath ?? undefined);
  } else {
    vscode.window.showErrorMessage("mq not found in PATH");
  }
}

async function initializeLspServer(context: vscode.ExtensionContext) {
  if (process.env._MQ_DEBUG_BIN) {
    await startLspServer();
    return;
  }

  const config = vscode.workspace.getConfiguration("mq");
  const configLspPath = config.get<string>("lspPath");

  if (configLspPath) {
    await startLspServer();
    return;
  }

  const ext = process.platform === "win32" ? ".exe" : "";
  const storageLspPath = path.join(
    context.globalStorageUri.fsPath,
    "bin",
    `mq-lsp${ext}`,
  );

  if (fs.existsSync(storageLspPath)) {
    await promptUpdateAndStartFromStorage(context, storageLspPath);
    return;
  }

  const lspInPath = await which("mq-lsp", { nothrow: true });

  if (lspInPath !== null) {
    await promptUpdateAndStartFromPath(context);
    return;
  }

  await promptInstallAndStart(context);
}

export async function activate(context: vscode.ExtensionContext) {
  globalStorageBinPath = path.join(context.globalStorageUri.fsPath, "bin");

  // Initialize status bar manager
  statusBarManager = new LspStatusBarManager();
  context.subscriptions.push(statusBarManager);

  // Update status bar visibility when active editor changes
  context.subscriptions.push(
    vscode.window.onDidChangeActiveTextEditor((editor) => {
      statusBarManager?.updateVisibility(editor);
    }),
  );

  // Set initial visibility
  statusBarManager.updateVisibility(vscode.window.activeTextEditor);

  registerNewCommand(context);
  registerVirtualDocumentProvider(context);
  registerLspCommands(context);
  registerDebugCommands(context);
  registerMqExecutionCommands(context);
  registerMqTestController(context);
  await initializeLspServer(context);
}

export function deactivate(): Thenable<void> | undefined {
  if (!client) {
    return undefined;
  }
  return client.stop();
}

const selectedText = () => {
  const editor = vscode.window.activeTextEditor;
  if (!editor) {
    vscode.window.showErrorMessage("No active editor");
    return null;
  }

  const selection = editor.selection;
  const selectedText = editor.document.getText(selection);

  if (!selectedText) {
    vscode.window.showErrorMessage("No text selected");
    return null;
  }

  return selectedText;
};

const executeCommand = async (
  command: (typeof COMMANDS)[number],
  script: string,
  input: string,
  inputFormat: InputFormat,
) => {
  if (!client) {
    vscode.window.showErrorMessage("LSP server is not running");
    return;
  }

  try {
    const result = await client.sendRequest(lc.ExecuteCommandRequest.type, {
      command,
      arguments: [script, input, inputFormat],
    });

    if (result) {
      const outputChannel = vscode.window.createOutputChannel(
        "mq LSP Output",
        "markdown",
      );
      outputChannel.clear();
      outputChannel.appendLine(result);
      outputChannel.show();

      const copyAction = "Copy result to clipboard";
      const selection = await vscode.window.showInformationMessage(
        "mq executed.",
        copyAction,
      );

      if (selection === copyAction) {
        try {
          await vscode.env.clipboard.writeText(result);
          vscode.window.showInformationMessage("Result copied to clipboard.");
        } catch {
          vscode.window.showErrorMessage("Failed to copy result to clipboard.");
        }
      }
    } else {
      await vscode.window.showErrorMessage("No result from LSP server");
    }
  } catch (error) {
    await vscode.window.showErrorMessage(
      `Failed to run text: ${error instanceof Error ? error.message : "Unknown error"
      }`,
    );
  }
};

async function resolveLspPath(
  providedLspPath: string | undefined,
  config: vscode.WorkspaceConfiguration,
): Promise<string | null> {
  if (process.env._MQ_DEBUG_BIN) {
    return process.env._MQ_DEBUG_BIN;
  }
  if (providedLspPath) {
    return providedLspPath;
  }

  const configLspPath = config.get<string>("lspPath");
  if (configLspPath) {
    return configLspPath;
  }

  const ext = process.platform === "win32" ? ".exe" : "";
  const storageLspPath = globalStorageBinPath
    ? path.join(globalStorageBinPath, `mq-lsp${ext}`)
    : null;

  if (storageLspPath && fs.existsSync(storageLspPath)) {
    return storageLspPath;
  }

  return await which("mq-lsp", { nothrow: true });
}

function buildLspExecutable(
  lspPath: string,
  config: vscode.WorkspaceConfiguration,
): lc.Executable {
  const enableTypeCheck = config.get<boolean>("typeCheck.enableTypeCheck");
  const strictArray = config.get<boolean>("typeCheck.strictArray");
  const inputType = (config.get<string>("typeCheck.inputType") ?? "").trim();
  const enableLint = config.get<boolean>("lint.enableLint");
  const disabledLintRules = config.get<string[]>("lint.disabledRules") ?? [];
  const workspaceFolders = vscode.workspace.workspaceFolders;
  const workspacePaths =
    workspaceFolders && workspaceFolders.length > 0
      ? workspaceFolders.map((folder) => folder.uri.fsPath)
      : [process.cwd()];

  const multiWorkspaceArgs = workspacePaths.flatMap((path) => ["-M", path]);
  const lintArgs = enableLint
    ? [
        "--enable-lint",
        ...disabledLintRules.flatMap((ruleId) => ["--disable-lint-rule", ruleId]),
      ]
    : [];

  return {
    command: lspPath,
    args: [
      ...multiWorkspaceArgs,
      ...[
        enableTypeCheck ? "--enable-type-checking" : "",
        enableTypeCheck && strictArray ? "--strict-array" : "",
      ].filter((v) => v !== ""),
      ...(enableTypeCheck && inputType !== "" ? ["--input-type", inputType] : []),
      ...lintArgs,
    ],
    options: {},
  };
}

const startLspServer = async (providedLspPath?: string) => {
  if (client !== null) {
    if (client.state === lc.State.Running || client.state === lc.State.Starting) {
      return;
    }
    // client exists but in a non-running state (e.g. startFailed), reset it
    client = null;
  }

  const config = vscode.workspace.getConfiguration("mq");
  const lspPath = await resolveLspPath(providedLspPath, config);

  if (lspPath === null) {
    vscode.window.showErrorMessage("mq not found in PATH");
    statusBarManager?.updateStatusBar(lc.State.Stopped);
    return;
  }

  const run = buildLspExecutable(lspPath, config);

  const serverOptions: lc.ServerOptions = {
    run,
    debug: {
      ...run,
      options: {
        ...run.options,
      },
    },
  };

  const clientOptions: lc.LanguageClientOptions = {
    documentSelector: [{ scheme: "file", language: "mq" }],
  };

  client = new lc.LanguageClient(
    "mq",
    "mq Language Server",
    serverOptions,
    clientOptions,
  );

  // Update status bar when client state changes
  client.onDidChangeState((event) => {
    statusBarManager?.updateStatusBar(event.newState);
  });

  statusBarManager?.updateStatusBar(lc.State.Starting);
  try {
    await client.start();
    statusBarManager?.updateStatusBar(lc.State.Running);
  } catch (error) {
    client = null;
    statusBarManager?.updateStatusBar(lc.State.Stopped);
    vscode.window.showErrorMessage(
      `mq: Failed to start LSP server: ${error instanceof Error ? error.message : "Unknown error"}`,
    );
  }
};

const stopLspServer = async () => {
  if (!client) {
    return undefined;
  }
  if (client.state === lc.State.Running || client.state === lc.State.Starting) {
    try {
      await client.stop();
    } catch {
      // ignore errors
    }
  }
  client = null;
  statusBarManager?.updateStatusBar(lc.State.Stopped);
};

function getTargetTriple(): string | null {
  const platform = process.platform;
  const arch = process.arch;

  if (platform === "darwin" && arch === "arm64") {
    return "aarch64-apple-darwin";
  }
  if (platform === "linux" && arch === "x64") {
    return "x86_64-unknown-linux-gnu";
  }
  if (platform === "linux" && arch === "arm64") {
    return "aarch64-unknown-linux-gnu";
  }
  if (platform === "win32" && arch === "x64") {
    return "x86_64-pc-windows-msvc";
  }
  if (platform === "win32" && arch === "arm64") {
    return "aarch64-pc-windows-msvc";
  }
  return null;
}

function downloadFile(url: string, dest: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const file = fs.createWriteStream(dest);

    const request = (targetUrl: string) => {
      https
        .get(targetUrl, (response: import("http").IncomingMessage) => {
          if (
            response.statusCode === 301 ||
            response.statusCode === 302 ||
            response.statusCode === 307 ||
            response.statusCode === 308
          ) {
            const location = response.headers.location;
            if (location) {
              request(location);
              return;
            }
          }

          if (response.statusCode !== 200) {
            file.close();
            fs.unlink(dest, () => {});
            reject(
              new Error(`Download failed with status ${response.statusCode}`),
            );
            return;
          }

          response.pipe(file);
          file.on("finish", () => {
            file.close();
            resolve();
          });
        })
        .on("error", (err: Error) => {
          file.close();
          fs.unlink(dest, () => {});
          reject(err);
        });
    };

    request(url);
  });
}

async function downloadFromRelease(
  context: vscode.ExtensionContext,
  force: boolean,
): Promise<string | null> {
  const target = getTargetTriple();
  if (!target) {
    vscode.window.showErrorMessage(
      `No prebuilt binary available for ${process.platform}/${process.arch}. Please use the cargo install method instead.`,
    );
    return null;
  }

  const version: string = context.extension.packageJSON.version;
  const ext = process.platform === "win32" ? ".exe" : "";
  const binDir = path.join(context.globalStorageUri.fsPath, "bin");
  const lspDest = path.join(binDir, `mq-lsp${ext}`);
  const dbgDest = path.join(binDir, `mq-dbg${ext}`);

  if (!force && fs.existsSync(lspDest)) {
    return lspDest;
  }

  const baseUrl = `https://github.com/harehare/mq/releases/download/v${version}`;
  const lspUrl = `${baseUrl}/mq-lsp-${target}${ext}`;
  const dbgUrl = `${baseUrl}/mq-dbg-${target}${ext}`;

  return vscode.window.withProgress(
    {
      location: vscode.ProgressLocation.Notification,
      title: "mq: Downloading binaries from GitHub Releases...",
      cancellable: false,
    },
    async () => {
      try {
        await fs.promises.mkdir(binDir, { recursive: true });

        await Promise.all([
          downloadFile(lspUrl, lspDest),
          downloadFile(dbgUrl, dbgDest),
        ]);

        if (process.platform !== "win32") {
          await Promise.all([
            fs.promises.chmod(lspDest, 0o755),
            fs.promises.chmod(dbgDest, 0o755),
          ]);
        }

        await context.globalState.update(
          MQ_VERSION_KEY,
          context.extension.packageJSON.version,
        );

        vscode.window.showInformationMessage(
          "mq: Binaries downloaded successfully.",
        );
        return lspDest;
      } catch (error) {
        vscode.window.showErrorMessage(
          `mq: Download failed: ${error instanceof Error ? error.message : "Unknown error"}`,
        );
        return null;
      }
    },
  );
}

async function chooseInstallMethod(): Promise<"release" | "cargo" | null> {
  const items = [
    {
      label: "$(cloud-download) Download from GitHub Releases",
      description: "Recommended — fast, no Rust toolchain required",
      value: "release" as const,
    },
    {
      label: "$(tools) Install via Cargo",
      description: "Build from source using cargo install",
      value: "cargo" as const,
    },
  ];

  const selected = await vscode.window.showQuickPick(items, {
    placeHolder: "Choose installation method for mq-lsp and mq-dbg",
  });

  return selected?.value ?? null;
}

const installServers = async (
  context: vscode.ExtensionContext,
  force: boolean,
): Promise<string | null> => {
  const method = await chooseInstallMethod();

  if (method === null) {
    return null;
  }

  if (method === "release") {
    return await downloadFromRelease(context, force);
  }

  const cargoPath = await which("cargo", { nothrow: true });

  if (cargoPath === null) {
    vscode.window.showErrorMessage("Cargo not found in PATH");
    return null;
  }

  const installLspCommand = `cargo install --git https://github.com/harehare/mq.git mq-lsp${force ? " --force" : ""}`;
  const installDapCommand = `cargo install --git https://github.com/harehare/mq.git mq-run --bin mq-dbg --features="debugger"${force ? " --force" : ""}`;

  const installTask = new vscode.Task(
    { type: "cargo", task: "install-lsp-server" },
    vscode.TaskScope.Workspace,
    "Install LSP Server",
    "mq-lsp",
    new vscode.ShellExecution(
      [installLspCommand, installDapCommand].join(" && "),
    ),
  );

  try {
    const execution = await vscode.tasks.executeTask(installTask);
    await context.globalState.update(
      MQ_VERSION_KEY,
      context.extension.packageJSON.version,
    );

    await new Promise<void>((resolve) => {
      const disposable = vscode.tasks.onDidEndTaskProcess((e) => {
        if (e.execution === execution) {
          disposable.dispose();
          resolve();
        }
      });
    });
    return null;
  } catch (error) {
    vscode.window.showErrorMessage(
      `Installation task failed: ${error instanceof Error ? error.message : "Unknown error"}`,
    );
    return null;
  }
};
