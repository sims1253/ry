import * as vscode from "vscode";
import { type OutputChannel } from "vscode";
import { type LanguageClientOptions, State } from "vscode-languageclient";
import {
  LanguageClient,
  RevealOutputChannelOn,
} from "vscode-languageclient/node";
import { LOG_CHANNEL_NAME, RY_SERVER_SUBCOMMAND } from "./constants";
import { logger } from "./logger";
import {
  getExtensionSettings,
  getGlobalSettings,
  getWorkspaceSettings,
} from "./settings";

/**
 * Document selectors supported by `ry-lsp`. Notebook cells are omitted until
 * the server models cross-cell notebook scope (#931).
 */
export const DOCUMENT_SELECTOR: NonNullable<
  LanguageClientOptions["documentSelector"]
> = [
  { scheme: "file", language: "r" },
  { scheme: "untitled", language: "r" },
  { scheme: "file", pattern: "**/{ry.toml}" },
];

/**
 * Construct and start the language server client.
 *
 * `binaryPath` must be pre-resolved by the caller via
 * `findRyBinaryPath()` (which honors workspace trust) so the launched
 * binary is the same one that was version-gated and displayed.
 */
export async function startServer(
  namespace: string,
  binaryPath: string,
  outputChannel: OutputChannel,
  traceOutputChannel: OutputChannel,
) {
  // The server falls back to `globalSettings` when `settings` is empty.
  const initializationOptions = {
    settings: getExtensionSettings(namespace),
    globalSettings: getGlobalSettings(namespace),
  };
  logger.info(
    `Initialization options: ${JSON.stringify(initializationOptions, null, 4)}`,
  );

  // Scope the level to ry's own crates, matching the server's `ry=warn` default.
  const logLevel = vscode.workspace
    .getConfiguration(namespace)
    .get<string>("logLevel", "warn");
  const serverArgs = [RY_SERVER_SUBCOMMAND, "--log-level", `ry=${logLevel}`];
  logger.info(
    `ry language server command: '${[binaryPath, ...serverArgs].join(" ")}'`,
  );

  const serverOptions = { command: binaryPath, args: serverArgs };

  const clientOptions: LanguageClientOptions = {
    // Register the server for R documents (and ry.toml).
    documentSelector: DOCUMENT_SELECTOR,
    outputChannel,
    traceOutputChannel,
    revealOutputChannelOn: RevealOutputChannelOn.Never,
    initializationOptions,
    synchronize: { configurationSection: namespace },
    middleware: {
      workspace: {
        configuration: async (params, token, next) => {
          const values = await next(params, token);
          if (!Array.isArray(values)) return values;
          return params.items.map((item, index) => {
            if (item.section !== namespace) return values[index];
            const folder = item.scopeUri
              ? vscode.workspace.getWorkspaceFolder(
                  vscode.Uri.parse(item.scopeUri),
                )
              : undefined;
            return folder
              ? getWorkspaceSettings(namespace, folder)
              : getGlobalSettings(namespace);
          });
        },
      },
    },
  };

  const newLSClient = new LanguageClient(
    namespace,
    `${LOG_CHANNEL_NAME} Language Server`,
    serverOptions,
    clientOptions,
  );

  newLSClient.onDidChangeState((e) =>
    logger.debug(`Server State: ${State[e.newState]}`),
  );

  logger.info("Server: Start requested.");
  try {
    await newLSClient.start();
  } catch (error) {
    try {
      await newLSClient.dispose();
    } catch (cleanupError) {
      const cleanupMessage =
        cleanupError instanceof Error
          ? cleanupError.message
          : String(cleanupError);
      logger.error(`Server cleanup failed: ${cleanupMessage}`);
    }
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(`Server failed to start at ${binaryPath}: ${message}`);
  }
  return newLSClient;
}

export function stopServer(client: LanguageClient): Promise<void> {
  logger.info("Server: Stop requested");
  return client.dispose();
}
