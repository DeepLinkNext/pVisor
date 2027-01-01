/** Native parser capabilities used by the process fixtures. */
export const contract = {
  schema_version: 1,
  operation: "capabilities",
  task: ["--config", "--no-agent-defaults", "--stage", "--timeout", "--overlaynet-deny-all", "--rootfs"],
  run: ["--workspace-stage", "--network", "--timeout", "--workspace-from", "--config", "--no-agent-defaults", "--stage", "--overlaynet-deny-all", "--rootfs"],
  apply: ["--path", "--dry-run", "--json", "--diff", "--approved"],
  apply_diff_json: true,
  status: ["--json", "--lifecycle"],
  exec: ["--interactive", "--tty"],
  exec_stage_path: true,
};
