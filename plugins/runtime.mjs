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

async function probeRuntime(binary, { imageWorkspace, workspaceFrom, selecting, terminal, statusOnly }) {
  try {
    const { stdout } = await promisify(execFile)(binary, ["--capabilities"], {
      timeout: 10_000, maxBuffer: 256 * 1024,
    });
    const contract = JSON.parse(stdout);
    const flags = (value) => Array.isArray(value) && value.every((flag) => typeof flag === "string");
    if (contract?.operation !== "capabilities" || contract.schema_version !== 1 ||
        !["run", "apply", "status", "exec"].every((key) => contract[key] === undefined || flags(contract[key]))) {
      throw new Error("Invalid native CLI capabilities");
    }
    const requireFlags = (command, ...required) => {
      for (const flag of required) {
        if (!contract[command]?.includes(flag)) {
          throw new Error(`CAPABILITY_UNSUPPORTED: ${command} lacks ${flag}`);
        }
      }
    };
    if (terminal || statusOnly || !selecting) requireFlags("status", "--json", "--lifecycle");
    if (terminal) {
      if (contract.exec_stage_path !== true) {
        throw new Error("CAPABILITY_UNSUPPORTED: exec lacks stage path support");
      }
      requireFlags("exec", "--interactive", "--tty");
    }
    if (!terminal && !statusOnly && !selecting) {
      if (imageWorkspace) requireFlags("run", "--workspace-stage", "--network", "--timeout");
      else requireFlags("run", "--config", "--no-agent-defaults", "--stage", "--timeout", "--overlaynet-deny-all", "--rootfs");
    }
    if (selecting) {
      requireFlags("apply", "--path", "--dry-run", "--json", "--diff", "--approved");
      if (Object.hasOwn(contract, "apply_diff_json") && typeof contract.apply_diff_json !== "boolean") {
        throw new Error("Invalid apply_diff_json capability");
      }
      if (contract.apply_diff_json !== true) {
        throw new Error("CAPABILITY_UNSUPPORTED: apply requires apply_diff_json: true");
      }
    }
    if (workspaceFrom) requireFlags("run", "--workspace-from");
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
