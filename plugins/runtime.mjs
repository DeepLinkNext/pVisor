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

/** Probe required CLI capabilities; package and runtime versions are independent. */
export async function checkRuntimeContract(binary, { reviewedApply = false } = {}) {
  return (await probeRuntime(binary, reviewedApply)).binary;
}

async function probeRuntime(binary, reviewedApply, imageWorkspace) {
  const run = promisify(execFile);
  let jsonDiff = false;
  let approvedSelection = false;
  try {
    // Only an old CLI's unknown-option response permits legacy discovery.
    const response = await run(binary, ["--session-contract"], { timeout: 10_000, maxBuffer: 256 * 1024 })
      .catch((error) => {
        if (error.code === 125 && !error.signal && !error.killed) return null;
        throw error;
      });
    const contract = response && JSON.parse(response.stdout);
    if (response && (contract?.operation !== "session_contract" || contract.schema_version !== 1 ||
        !["task", "run", "apply", "status"].every((key) => Array.isArray(contract[key]) &&
          contract[key].every((flag) => typeof flag === "string")))) {
      throw new Error("Invalid native Session contract");
    }
    for (const [command, flags] of [
      imageWorkspace ? ["run", ["--workspace-stage", "--network", "--timeout"]] : ["spawn", ["--safe", "--no-agent-defaults", "--stage", "--timeout", "--overlaynet-deny-all"]],
      ["apply", ["--path", "--dry-run", "--json", ...(reviewedApply ? ["--reviewed"] : [])]],
    ]) {
      const advertised = new Set(contract ? contract[command === "spawn" ? "task" : command] :
        (await run(binary, [command, "--help"], { timeout: 10_000, maxBuffer: 256 * 1024 })).stdout.split(/\s+/));
      if (command === "apply") {
        jsonDiff = advertised.has("--json-diff");
        approvedSelection = advertised.has("--approved");
      }
      for (const flag of flags) {
        if (!advertised.has(flag)) {
          throw new Error(`${command} lacks ${flag}`);
        }
      }
    }
    return { binary, jsonDiff, approvedSelection, session: !!contract,
      lifecycle: contract?.status.includes("--lifecycle"), workspaceFrom: contract?.run.includes("--workspace-from") };
  } catch (error) {
    throw new Error(`Incompatible pVisor at ${binary}: ${error.message}. ${installation} No downgraded execution is allowed.`);
  }
}

/** Optional read-only capability; a failed probe is not permission to guess. */
export async function supportsLifecycleStatus(binary) {
  const { stdout } = await promisify(execFile)(binary, ["status", "--help"], {
    timeout: 10_000, maxBuffer: 256 * 1024,
  });
  return /--lifecycle(?:\s|$)/.test(stdout);
}

/** Use an operator override or the host PATH; never install or download a runtime. */
export async function resolveRuntime(override, options) {
  return (await resolveRuntimeInfo(override, options)).binary;
}

export async function resolveRuntimeInfo(override, { searchPath = process.env.PATH || "", reviewedApply = false, imageWorkspace = false } = {}) {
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
  return probeRuntime(binary, reviewedApply, imageWorkspace);
}
