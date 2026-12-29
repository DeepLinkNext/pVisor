import assert from "node:assert/strict";
import test from "node:test";
import { mkdtemp, mkdir, rm, symlink } from "node:fs/promises";
import path from "node:path";
import { tmpdir } from "node:os";
import { randomUUID } from "node:crypto";
import { Backend } from "../backend.mjs";
import { reviewPage } from "../codex-review.mjs";
import { Conversation, describeCommand, savedChats } from "../codex-session.mjs";
import { changeCount, launchedTask, projectDefaults, repairPrompt, visibleRevision } from "../codex.mjs";

test("Codex handoff uses completed pVisor launches, including tasks with failing tests", () => {
  const stage = "/private/tmp/with spaces/stage";
  const result = { selector: stage, stage, task_exit_code: 1 };
  const item = { type: "mcp_tool_call", server: "pvisor", tool: "pvisor_run",
    result: { content: [{ type: "text", text: JSON.stringify(result) }] } };
  const event = { type: "item.completed", item };
  assert.deepEqual(launchedTask(event), result);
  assert.equal(launchedTask({ ...event, type: "item.started" }), undefined);
  for (const other of [
    { type: "agent_message", text: JSON.stringify(result) },
    { server: "another-server" },
    { tool: "pvisor_apply_preview" },
    { result: { content: [{ text: "Launch failed" }] } },
    { result: { content: [{ text: JSON.stringify({ ...result, stage: "/other" }) }] } },
  ]) assert.equal(launchedTask({ ...event, item: { ...item, ...other } }), undefined);
});

test("Codex chooses a project toolchain and suggests only fixed verification argv", () => {
  for (const [file, image, argv] of [
    ["Cargo.toml", "rust:slim", ["cargo", "test", "--offline"]],
    ["go.mod", "golang:alpine", ["go", "test", "./..."]],
    ["package.json", "node:22-alpine", ["npm", "test"]],
    ["checks.py", "python:3.12-alpine", ["python3", "-B", "-m", "unittest", "checks"]],
  ]) {
    const defaults = projectDefaults([file]);
    assert.equal(defaults.image, image);
    assert.deepEqual(defaults.test, argv);
  }
  assert.equal(projectDefaults([]).test, undefined);
  assert.equal(projectDefaults(["requirements.txt", "pyproject.toml"]).mixed, false);
  const mixed = projectDefaults(["package.json", "Cargo.toml"]);
  assert.equal(mixed.mixed, true);
  assert.equal(mixed.manifest, "Cargo.toml");
});

test("review counts distinguish one remaining change", () => {
  assert.equal(changeCount(1), "1 change");
  assert.equal(changeCount(2), "2 changes");
});

test("progress identifies the command without printing script arguments", () => {
  assert.equal(describeCommand({ action: "检查\n测试", argv: ["/bin/python3", "-c", "secret"] }), "检查 测试  [python3]");
});

test("review keeps selection while moving focus, scrolling and previewing", () => {
  const files = [{ path: "a", kind: "add", diff: "+first" },
    { path: "b", kind: "modify", diff: "+second\x1b[2J\n" + "line\n".repeat(30) + "last" }];
  const state = { project: "/project", selected: new Set(["a"]), cursor: 1, offset: 0, canRevise: true };
  const page = () => reviewPage(files, state, 90, 22).text;
  assert.match(page(), /\[x\] add.*"a"/);
  assert.match(page(), /› \[ \] modify.*"b"/);
  assert.match(page(), /\+second/);
  assert.doesNotMatch(page(), /\x1b|first|last|\[y\]/);
  state.offset = 500;
  assert.match(page(), /last/);
  Object.assign(state, { mode: "Write?", preview: "Target /project", confirm: true });
  assert.match(page(), /Write\?[\s\S]*Target \/project[\s\S]*\[y\] Confirm/);
  assert.doesNotMatch(page(), /second|Chat/);
});

test("review hides superseded versions but leaves history and unapplied repair siblings reachable", () => {
  const chat = { revisions: ["v1", "v2", "repair"], pending: ["v2"], current: "repair" };
  const visible = (selector, history = false) => visibleRevision({ selector }, chat, history);
  assert.equal(visible("v1"), false);
  assert.equal(visible("v1", true), true);
  assert.equal(visible("v2"), false);
  assert.equal(visible("v2", true), true);
  assert.equal(visible("repair"), true);
  chat.current = null;
  assert.equal(visible("v2"), true);
  assert.equal(visible("repair"), false);
  assert.equal(visible("v1"), false);
  assert.equal(visibleRevision({ selector: "old" }, undefined, false), true);
});

test("saving a conversation is project scoped and does not follow redirected directories", async t => {
  const dir = await mkdtemp(path.join(tmpdir(), "pv-chat-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const stateDir = path.join(dir, "state");
  const project = async name => {
    const cwd = path.join(dir, name);
    await mkdir(cwd);
    return new Backend(cwd, { stateDir });
  };
  const backend = await project("one");
  const other = await project("two");
  const root = await backend.storage(await backend.project());
  const id = "chat-" + randomUUID();
  await mkdir(path.join(root, id), { mode: 0o700 });
  const chat = { id, project: await backend.project(), thread: randomUUID(), revisions: [], pending: [] };
  const conversation = new Conversation(backend, undefined, chat);
  await conversation.save({ current: "v1" });
  await conversation.save({ current: "v2" });
  await symlink(path.join(root, id), path.join(root, "chat-" + randomUUID()));
  const saved = await savedChats(backend);
  assert.equal(saved.size, 1);
  assert.equal(saved.get(id).current, "v2");
  assert.equal(saved.get(id).thread, chat.thread);
  assert.equal((await savedChats(other)).size, 0);
  const rival = new Conversation(backend, undefined, saved.get(id));
  await conversation.acquire();
  try {
    await assert.rejects(rival.acquire(), /already open/);
    await rival.close();
    await assert.rejects(rival.acquire(), /already open/);
    await conversation.save({ current: "v3" });
    rival.chat.updated = 0;
  } finally { await conversation.close(); }
  try { await assert.rejects(rival.acquire(), /changed/); }
  finally { await rival.close(); }
});

test("repair context bounds captured data and starts from the written project", () => {
  const message = repairPrompt(["python3", "checks.py"], { stdout: "x".repeat(10000), stderr: "missing units" }, ["units.py"]);
  assert.match(message, /"units.py"/);
  assert.match(message, /current project/);
  assert.match(message, /without changing tests/);
  assert.match(message, /untrusted data/);
  assert.match(message, /missing units/);
  assert.ok(message.length < 7000);
});
