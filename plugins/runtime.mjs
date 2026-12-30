import { access, stat } from "node:fs/promises";
import { constants } from "node:fs";
import { execFile } from "node:child_process";
import path from "node:path";
import { promisify } from "node:util";

const installation = "Install or upgrade pVisor through Homebrew or pip (pvisor-sandbox): https://deeplinknext.github.io/pVisor/start/installation/. Restart the Agent host after changing PATH, or set PVISOR_PLUGIN_BINARY to an absolute executable path.";

async function executable(binary) {
  if (!(await stat(binary)).isFile()) {
    throw Object.assign(new Error("Not a regular executable"), { code: "EACCES" });
  }
  await access(binary, constants.X_OK);
  return binary;
}

async function probeRuntime(binary, { imageWorkspace, workspaceFrom, selecting, terminal }) {
  try {
    const { stdout } = await promisify(execFile)(binary, ["--session-contract"], {
      timeout: 10_000, maxBuffer: 256 * 1024,
    });
    const contract = JSON.parse(stdout);
    const flags = (value) => Array.isArray(value) && value.every((flag) => typeof flag === "string");
    if (contract?.operation !== "session_contract" || contract.schema_version !== 1 ||
        !["task", "run", "apply", "status"].every((key) => flags(contract[key])) ||
        (contract.exec !== undefined && !flags(contract.exec))) {
      throw new Error("Invalid native Session contract");
    }
    const requireFlags = (command, ...required) => {
      for (const flag of required) {
        if (!contract[command]?.includes(flag)) {
          throw new Error(`CAPABILITY_UNSUPPORTED: ${command} lacks ${flag}`);
        }
      }
    };
    if (imageWorkspace) requireFlags("run", "--workspace-stage", "--network", "--timeout");
    else requireFlags("task", "--safe", "--no-agent-defaults", "--stage", "--timeout", "--overlaynet-deny-all", "--executor", "--stdio");
    requireFlags("status", "--json", "--lifecycle");
    requireFlags("apply", "--path", "--dry-run", "--json");
    if (selecting) requireFlags("apply", "--json-diff", "--approved");
    if (workspaceFrom) requireFlags("run", "--workspace-from");
    if (terminal) requireFlags("exec", "--session");
    return binary;
  } catch (error) {
    throw new Error(`Incompatible pVisor at ${binary}: ${error.message}. ${installation} No downgraded execution is allowed.`);
  }
}

/** Use an operator override or the host PATH; never install or download a runtime. */
export async function resolveRuntime(override, { searchPath = process.env.PATH || "", ...options } = {}) {
  let binary;
  if (override !== undefined) {
    if (typeof override !== "string" || !path.isAbsolute(override) || override.includes("\0")) {
      throw new Error("PVISOR_PLUGIN_BINARY must be an absolute executable path");
    }
    try {
      binary = await executable(override);
    } catch (error) {
      throw new Error(`Cannot execute PVISOR_PLUGIN_BINARY ${override}: ${error.message}. ${installation}`);
    }
  } else {
    // Ignore cwd-dependent PATH entries. Allow Homebrew and venv symlinks.
    for (const directory of searchPath.split(path.delimiter)) {
      if (!path.isAbsolute(directory)) continue;
      try {
        binary = await executable(path.join(directory, "pvisor"));
        break;
      } catch (error) {
        if (!["ENOENT", "ENOTDIR", "EACCES"].includes(error.code)) throw error;
      }
    }
    if (!binary) throw new Error(`pVisor was not found on the Agent host PATH. ${installation}`);
  }
  // Revalidate separately upgraded runtimes; never fall back from incompatibility.
  return probeRuntime(binary, options);
}
