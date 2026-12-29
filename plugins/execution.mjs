import { realpath, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

// The runtime resolves the operator's reference. Never interpret image= as a host path.
const imageRoot = /^image=[a-z0-9][a-z0-9._-]*(?::[0-9]+(?=\/))?(?:\/[a-z0-9][a-z0-9._-]*)*(?::[a-zA-Z0-9_][a-zA-Z0-9_.-]*)?(?:@sha256:[a-f0-9]{64})?$/;

function overlaps(a, b) {
  const inside = (parent, child) => {
    const relative = path.relative(parent, child);
    return relative === "" || (!relative.startsWith(`..${path.sep}`) && relative !== ".." && !path.isAbsolute(relative));
  };
  return inside(a, b) || inside(b, a);
}

/** Operator policy only. No tool schema accepts these values. */
export function executionPolicy(mode = "auto", allowHostFallback = "false", rootfs) {
  if (!["auto", "vm", "host"].includes(mode)) throw new Error("PVISOR_PLUGIN_EXECUTION must be auto, vm or host");
  if (!["true", "false"].includes(allowHostFallback)) throw new Error("PVISOR_PLUGIN_ALLOW_HOST_FALLBACK must be true or false");
  if (rootfs !== undefined && (typeof rootfs !== "string" || rootfs.includes("\0") ||
      !(path.isAbsolute(rootfs) || imageRoot.test(rootfs)))) {
    throw new Error("PVISOR_PLUGIN_VM_ROOTFS must be an absolute prepared Linux rootfs directory or image=NAME[:TAG]");
  }
  return { mode, allowHostFallback: allowHostFallback === "true", rootfs };
}

export function supportsHostStaging() {
  return os.platform() === "linux";
}

/** Preflight selects once, before user argv starts. Never retry after launch. */
export async function selectExecution(policy, { binary, project, state, execute, signal, hostToolchain = false }) {
  const hostUnavailable = "Host staging requires Linux; configure a VM with PVISOR_PLUGIN_VM_ROOTFS";
  if (policy.mode === "host") {
    if (!supportsHostStaging()) {
      return { requested: "host", selected: null, ready: false, fallback: false, reason: hostUnavailable };
    }
    return { requested: "host", selected: "host", ready: true, fallback: false };
  }
  let rootfs = policy.rootfs;
  if (rootfs !== undefined && !rootfs.startsWith("image=")) {
    rootfs = await realpath(rootfs);
    const info = await stat(rootfs);
    if (!info.isDirectory() || (info.mode & 0o022) !== 0 ||
        (process.getuid && ![0, process.getuid()].includes(info.uid)) ||
        [project, state].some((protectedPath) => overlaps(rootfs, protectedPath))) {
      throw new Error("VM rootfs must be an owned/non-writable-by-others directory disjoint from project and plugin state; host / is forbidden");
    }
  }
  const observed = await execute(binary, ["doctor", "--json"], {
    cwd: project, signal, deadlineMs: 10_000, outputLimit: 256 * 1024,
  });
  if (observed.exit_code !== 0 || observed.interrupted || observed.truncated) {
    throw new Error("VM preflight unavailable; upgrade the native runtime for doctor --json. No automatic downgrade or task launch occurred");
  }
  let report;
  try { report = JSON.parse(observed.stdout); } catch { throw new Error("Invalid native VM preflight; no downgrade allowed"); }
  const capability = report?.vm;
  if (report?.schema_version !== 1 || report.operation !== "doctor" ||
      capability?.schema_version !== 1 || capability.operation !== "vm-check" ||
      typeof capability.can_create_vm !== "boolean" || typeof capability.reason !== "string" ||
      typeof capability.backend !== "string" || capability.boot_verified !== false ||
      !["embedded", "bundled_unloaded", "missing", "unsupported"].includes(capability.firmware)) {
    throw new Error("Invalid native VM preflight contract; no downgrade allowed");
  }
  const reasons = [];
  if (!capability.can_create_vm) reasons.push(capability.reason);
  if (["missing", "unsupported"].includes(capability.firmware)) reasons.push("VM firmware unavailable in this native installation");
  if (!rootfs) reasons.push("Set PVISOR_PLUGIN_VM_ROOTFS to image=alpine:3.20 or an absolute prepared Linux rootfs directory. Image mode may pull on the host");
  const ready = reasons.length === 0;
  if (ready && hostToolchain) {
    throw new Error("Host Rust toolchain shares are not a VM toolchain; prepare tools inside the VM rootfs and unset PVISOR_PLUGIN_RUST_TOOLCHAIN");
  }
  const requestedFallback = !ready && policy.mode === "auto" && policy.allowHostFallback;
  const fallback = requestedFallback && supportsHostStaging();
  if (requestedFallback && !fallback) reasons.push(hostUnavailable);
  return { requested: policy.mode, selected: ready ? "vm" : fallback ? "host" : null,
    ready: ready || fallback, fallback, reason: reasons.join("; ") || null,
    rootfs: rootfs ?? null, virtualization: capability,
    workflow: "preflight only; guest boot, tools, staging and completion are verified by the actual run, not this check" };
}
