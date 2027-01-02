/**
 * Command implementations — `ry.debugInformation`, `ry.explainRule`.
 */

import { execFile } from "child_process";
import { promisify } from "util";
import * as vscode from "vscode";
import { ResolvedBinary } from "./binary";
import { type ISettings } from "./settings";
import { versionToString } from "./version";

const execFileAsync = promisify(execFile);

export async function debugInformationCommand(
  binary: ResolvedBinary | undefined,
  settings: ISettings | undefined,
) {
  const lines: string[] = [];
  lines.push("## ry debug information");
  lines.push("");
  lines.push(`**Binary path**: ${binary?.path ?? "not resolved"}`);
  lines.push(
    `**Version**: ${binary?.version ? versionToString(binary.version) : "unknown"}`,
  );
  lines.push("");
  lines.push("**Settings:**");
  lines.push("```json");
  lines.push(JSON.stringify(settings ?? {}, null, 2));
  lines.push("```");
  lines.push("");
  lines.push("**Workspace folders:**");
  for (const folder of vscode.workspace.workspaceFolders ?? []) {
    lines.push(`- ${folder.name}: ${folder.uri.fsPath}`);
  }

  const output = lines.join("\n");
  const doc = await vscode.workspace.openTextDocument({
    content: output,
    language: "markdown",
  });
  await vscode.window.showTextDocument(doc);
}

export async function explainRuleCommand(binaryPath: string): Promise<void> {
  try {
    const { stdout } = await execFileAsync(
      binaryPath,
      ["explain", "rule", "--output-format", "json"],
      { encoding: "utf-8", timeout: 5000 },
    );
    const rules: { code: string; name: string; summary: string }[] =
      JSON.parse(stdout);
    const items = rules.map((rule) => ({
      label: rule.code,
      description: rule.name,
      detail: rule.summary,
    }));
    const picked = await vscode.window.showQuickPick(items, {
      placeHolder: "Select a rule to explain",
    });
    if (!picked) return;
    const doc = await vscode.workspace.openTextDocument({
      content: `# ${picked.label}: ${picked.description}\n\n${picked.detail}`,
      language: "markdown",
    });
    await vscode.window.showTextDocument(doc, { preview: true });
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    await vscode.window.showErrorMessage(`Failed to explain rule: ${message}`);
  }
}
