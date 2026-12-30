import assert from "node:assert/strict";
import { mkdir, mkdtemp, realpath, rm, symlink } from "node:fs/promises";
import os, { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { executionPolicy, selectExecution } from "../execution.mjs";

async function fixture(t) {
  const root = await realpath(await mkdtemp(path.join(tmpdir(), "pvisor-execution-")));
  t.after(() => rm(root, { recursive: true, force: true }));
  const project = path.join(root, "project"), state = path.join(root, "state"), rootfs = path.join(root, "rootfs");
  for (const dir of [project, state, rootfs]) await mkdir(dir, { mode: 0o700 });
  return { root, project, state, rootfs };
}

const capability = (extra = {}) => ({ schema_version: 1, operation: "vm-check", backend: "kvm",
  can_create_vm: true, firmware: "embedded", boot_verified: false, reason: "created", ...extra });
const transport = (vm, extra = {}) => async (_, args) => {
  assert.deepEqual(args, ["doctor", "--json"]);
  return { exit_code: 0, interrupted: false, truncated: false,
    stdout: JSON.stringify({ schema_version: 1, operation: "doctor", vm, ...extra }) };
};

test("execution defaults to VM-first without Host fallback; invalid operator values never become defaults", () => {
  assert.deepEqual(executionPolicy(), { mode: "auto", allowHostFallback: false, rootfs: undefined });
  for (const mode of ["", "container", "AUTO", null]) assert.throws(() => executionPolicy(mode));
  for (const allow of ["", "yes", true, null]) assert.throws(() => executionPolicy("auto", allow));
  assert.throws(() => executionPolicy("auto", "false", "relative"));
});

test("only explicit image references select an image VM, without a host path lookup", async (t) => {
  const context = { ...await fixture(t), binary: "/pvisor", execute: transport(capability()) };
  for (const image of ["python:3.12-alpine", "registry.example:5000/team/python:3.12", `alpine@sha256:${"a".repeat(64)}`]) {
    const rootfs = `image=${image}`;
    const ready = await selectExecution(executionPolicy("vm", "false", rootfs), context);
    assert.equal(ready.selected, "vm");
    assert.equal(ready.rootfs, rootfs);
    assert.equal(ready.fallback, false);
    assert.equal(ready.virtualization.boot_verified, false);
  }
  for (const invalid of ["image=", "image=/", "image=../host", "image=foo/../host", "image=foo:",
    "image=--unsafe", "image=alpine --stage", "image=foo\n", "image=user:secret@registry/agent"]) {
    assert.throws(() => executionPolicy("auto", "true", invalid), /VM_ROOTFS/);
  }
});

test("VM selection requires both current-process virtualization and an explicit rootfs", async (t) => {
  const f = await fixture(t);
  const context = { ...f, binary: "/pvisor", execute: transport(capability()) };
  const blocked = await selectExecution(executionPolicy(), context);
  assert.equal(blocked.selected, null); assert.equal(blocked.ready, false);
  assert.match(blocked.reason, /ROOTFS/);
  const ready = await selectExecution(executionPolicy("auto", "false", f.rootfs), context);
  assert.equal(ready.selected, "vm"); assert.equal(ready.fallback, false);
  assert.equal(ready.virtualization.boot_verified, false);
  await assert.rejects(selectExecution(executionPolicy("auto", "true", f.rootfs),
    { ...context, hostToolchain: true }), /Host Rust toolchain/);
  const missingFirmware = await selectExecution(executionPolicy("auto", "false", f.rootfs),
    { ...context, execute: transport(capability({ firmware: "missing" })) });
  assert.equal(missingFirmware.selected, null);
});

test("only explicit auto fallback authorizes Host, never vm-only mode or a broken probe", async (t) => {
  t.mock.method(os, "platform", () => "linux");
  const f = await fixture(t);
  const context = { ...f, binary: "/pvisor",
    execute: transport(capability({ can_create_vm: false, reason: "KVM permission denied" })) };
  const fallback = await selectExecution(executionPolicy("auto", "true"), context);
  assert.equal(fallback.selected, "host"); assert.equal(fallback.fallback, true);
  assert.match(fallback.reason, /permission denied/);
  const strict = await selectExecution(executionPolicy("vm", "true"), context);
  assert.equal(strict.selected, null);
  await assert.rejects(selectExecution(executionPolicy("auto", "true"),
    { ...context, execute: transport({}) }), /Invalid native/);
  for (const extra of [{ operation: "other" }, { schema_version: 2 }, { vm: null }]) {
    await assert.rejects(selectExecution(executionPolicy("auto", "true"),
      { ...context, execute: transport(capability({ can_create_vm: false }), extra) }), /Invalid native/);
  }
  await assert.rejects(selectExecution(executionPolicy("auto", "true"),
    { ...context, execute: async () => ({ exit_code: 1 }) }), /upgrade/);
  await assert.rejects(selectExecution(executionPolicy("auto", "true"),
    { ...context, execute: async () => ({ exit_code: 0, truncated: true }) }), /preflight unavailable/);
  assert.equal((await selectExecution(executionPolicy("host"),
    { ...context, execute: () => assert.fail("Explicit Host must not run VM probes") })).selected, "host");
});

test("macOS refuses Host staging and fallback but keeps VM execution", async (t) => {
  t.mock.method(os, "platform", () => "darwin");
  const f = await fixture(t);
  const context = { ...f, binary: "/pvisor", execute: transport(capability()) };
  for (const policy of [executionPolicy("host"), executionPolicy("auto", "true")]) {
    const result = await selectExecution(policy, context);
    assert.equal(result.selected, null);
    assert.equal(result.ready, false);
    assert.equal(result.fallback, false);
    assert.match(result.reason, /Host staging requires Linux/);
  }
  assert.equal((await selectExecution(executionPolicy("auto", "true", f.rootfs), context)).selected, "vm");
});

test("invalid rootfs configuration cannot be excused by fallback permission or symlinks", async (t) => {
  const f = await fixture(t);
  const context = { ...f, binary: "/pvisor", execute: transport(capability()) };
  const alias = path.join(f.root, "project-link");
  await symlink(f.project, alias);
  const nested = path.join(f.project, "..cache");
  await mkdir(nested, { mode: 0o700 });
  for (const rootfs of ["/", f.root, f.project, f.state, alias, nested]) {
    await assert.rejects(selectExecution(executionPolicy("auto", "true", rootfs), context), /rootfs/);
  }
  const sibling = `${f.project}-rootfs`;
  await mkdir(sibling, { mode: 0o700 });
  assert.equal((await selectExecution(executionPolicy("vm", "false", sibling), context)).rootfs, sibling);
});
