/** Native parser capabilities used by the process fixtures. */
export const contract = {
  schema_version: 1,
  operation: "session_contract",
  task: ["--safe", "--no-agent-defaults", "--stage", "--timeout", "--overlaynet-deny-all", "--executor", "--stdio"],
  run: ["--workspace-stage", "--network", "--timeout", "--workspace-from"],
  apply: ["--path", "--dry-run", "--json", "--json-diff", "--approved"],
  status: ["--json", "--lifecycle"],
  exec: ["--session"],
};
