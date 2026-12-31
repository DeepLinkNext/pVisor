import assert from "node:assert/strict";
import { chmod, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { resolveRuntime } from "../runtime.mjs";
import { contract } from "./capabilities.mjs";

async function fixture(t) {
  const root = await mkdtemp(path.join(tmpdir(), "pvisor-runtime-test-"));
  t.after(() => rm(root, { force: true, recursive: true }));
  const bin = path.join(root, "bin with spaces");
  await mkdir(bin);
  const binary = path.join(bin, "pvisor");
  const write = (output = contract) => writeFile(binary,
    `#!${process.execPath}\nif(process.argv[2]!=="--capabilities")process.exit(1);\nconsole.log(JSON.stringify(${JSON.stringify(output)}));\n`, { mode: 0o755 });
  await write();
  return { root, bin, binary, write };
}

test("the CLI must return a valid versioned capabilities response", async (t) => {
  const f = await fixture(t);
  assert.equal(await resolveRuntime(f.binary, { selecting: true, terminal: true }), f.binary);
  await f.write({ ...contract, apply_diff_json: "true" });
  await assert.rejects(resolveRuntime(f.binary, { selecting: true }), /Invalid apply_diff_json/);
  await f.write({ ...contract, apply: [...contract.apply, "--json-diff"], apply_diff_json: false });
  await assert.rejects(resolveRuntime(f.binary, { selecting: true }), /requires apply_diff_json: true/);
  assert.equal(await resolveRuntime(f.binary), f.binary);
  for (const invalid of [null, { ...contract, schema_version: 2 }, { ...contract, run: [] },
    { ...contract, operation: "session_contract" }, { ...contract, status: ["--json"] }, { ...contract, exec: "--session" }]) {
    await f.write(invalid);
    await assert.rejects(resolveRuntime(f.binary), /Incompatible pVisor/);
  }
});

test("status ignores unrelated launch flags, terminal still requires interactive exec", async (t) => {
  const f = await fixture(t);
  await f.write({ operation: "capabilities", schema_version: 1, run: contract.run, status: contract.status });
  assert.equal(await resolveRuntime(f.binary), f.binary);
  await assert.rejects(resolveRuntime(f.binary, { selecting: true }), /apply lacks --path/);
  await f.write({ operation: "capabilities", schema_version: 1, status: contract.status, exec_stage_path: true });
  assert.equal(await resolveRuntime(f.binary, { statusOnly: true }), f.binary);
  await assert.rejects(resolveRuntime(f.binary, { terminal: true }), /exec lacks --interactive/);
  await f.write({ ...contract, exec: ["--interactive"] });
  await assert.rejects(resolveRuntime(f.binary, { terminal: true }), /exec lacks --tty/);
});

test("exit 125 and malformed JSON never trigger help probes", async (t) => {
  const f = await fixture(t);
  const log = path.join(f.root, "calls");
  for (const fail of ["process.exit(125)", 'console.log("{")']) {
    await writeFile(log, "");
    await writeFile(f.binary, `#!${process.execPath}
import { appendFileSync } from "node:fs";
appendFileSync(${JSON.stringify(log)}, process.argv.slice(2).join(" ")+"\\n");
if(process.argv[2]==="--capabilities"){${fail}}
else console.log(${JSON.stringify(Object.values(contract).flat().join(" "))});`);
    await assert.rejects(resolveRuntime(f.binary), /Incompatible pVisor/);
    assert.equal(await readFile(log, "utf8"), "--capabilities\n");
  }
});

test("PATH resolves an independently installed runtime, including Homebrew/venv symlinks", async (t) => {
  const f = await fixture(t);
  const link = path.join(f.root, "links");
  await mkdir(link);
  await symlink(f.binary, path.join(link, "pvisor"));
  assert.equal(await resolveRuntime(undefined, { searchPath: link }), path.join(link, "pvisor"));
  assert.equal(await resolveRuntime(undefined, { searchPath: f.bin }), f.binary);
});

test("PATH skips non-executables and directories before an installed CLI", async (t) => {
  const f = await fixture(t);
  const bad = path.join(f.root, "bad");
  await mkdir(path.join(bad, "pvisor"), { recursive: true });
  const searchPath = `${bad}${path.delimiter}${f.bin}`;
  assert.equal(await resolveRuntime(undefined, { searchPath }), f.binary);
  await rm(path.join(bad, "pvisor"), { recursive: true });
  await writeFile(path.join(bad, "pvisor"), "not executable", { mode: 0o600 });
  assert.equal(await resolveRuntime(undefined, { searchPath }), f.binary);
});

test("missing runtime reports Homebrew/pip guidance and ignores cwd-dependent PATH entries", async () => {
  await assert.rejects(resolveRuntime(undefined, { searchPath: ":.:relative" }),
    /not found.*Homebrew or pip.*PVISOR_PLUGIN_BINARY/);
});

test("operator override wins and invalid overrides never fall back to PATH", async (t) => {
  const f = await fixture(t);
  const options = { searchPath: f.bin };
  assert.equal(await resolveRuntime(f.binary, { searchPath: "" }), f.binary);
  for (const override of ["", "pvisor", "relative/pvisor"]) {
    await assert.rejects(resolveRuntime(override, options), /absolute executable path/);
  }
  await assert.rejects(resolveRuntime(path.join(f.root, "missing"), options), /Cannot execute PVISOR_PLUGIN_BINARY/);
  await chmod(f.binary, 0o600);
  await assert.rejects(resolveRuntime(f.binary, options), /Cannot execute PVISOR_PLUGIN_BINARY/);
});

test("incompatible runtime is refused for PATH and overrides without fallback, including after upgrade", async (t) => {
  const f = await fixture(t);
  assert.equal(await resolveRuntime(f.binary), f.binary);
  await f.write({ ...contract, apply: [] });
  await assert.rejects(resolveRuntime(f.binary, { selecting: true }), /apply lacks --path.*Homebrew or pip/);
  const good = path.join(f.root, "good");
  await mkdir(good);
  await writeFile(path.join(good, "pvisor"), `#!${process.execPath}\nconsole.log(JSON.stringify(${JSON.stringify(contract)}));\n`, { mode: 0o755 });
  await assert.rejects(resolveRuntime(undefined, { selecting: true, searchPath: `${f.bin}${path.delimiter}${good}` }), /apply lacks --path/);
  await f.write({ ...contract, run: ["--workspace-stage", "--network", "--timeout"] });
  await assert.rejects(resolveRuntime(f.binary), /run lacks --config/);
  await f.write();
  assert.equal(await resolveRuntime(f.binary), f.binary);
});

test("failed CLI probes fail closed with upgrade guidance", async (t) => {
  const f = await fixture(t);
  await writeFile(f.binary, `#!${process.execPath}\nprocess.exit(2);\n`);
  await assert.rejects(resolveRuntime(f.binary), /Incompatible pVisor.*Homebrew or pip/s);
});
